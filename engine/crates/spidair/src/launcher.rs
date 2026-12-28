//! The Windows launcher. On Windows a `spidair.exe` started in an interactive console is a launcher for the whole session:
//! it holds the console and starts the engine as its child, the same executable, with `SPIDAIR_LAUNCHER_HANDOVER` set to
//! the hand-over file. The engine never waits for a child of its own. A `/restart` (or the restart the agent asked for)
//! writes the candidate's command line to that file, and the engine exits with [`HANDOVER_EXIT_CODE`]; the launcher then
//! starts the candidate in the same console. So the old engine is gone before the new one starts: at most one engine reads
//! the console, and the keys typed in between wait in the console for the new engine.
//!
//! The candidate that cannot start is not the end of the session. Two cases send the session back to the build that
//! handed over (the previous build, on the same session, with the restart's arguments and environment; the restart agent
//! variable is removed, so no continuation run starts):
//!
//! - the candidate cannot be started at all;
//! - the candidate exits non-zero before it is ready: its UI is up and its session open only once it has written the
//!   ready file (see `ready_marker`).
//!
//! The launcher prints `spidair: restart failed: <error>; back on <version>` for each. If the previous build cannot be
//! started either, the launcher prints the error with the session path and exits 1. A build that ignores the variable
//! (an older one) never writes the ready file: its exit 0 ends the session as before, and a non-zero exit is treated as a
//! failed start (the one case where an older build is not run as before).
//!
//! The launcher reads no key and writes no output of its own while the engine runs. It answers the console's control
//! events (Ctrl+C, Ctrl+Break, close, logoff, shutdown) as handled, so it is not ended by them; the console delivers each
//! event to every process on it, so the engine gets it as it would without a launcher. No control-event ignore is set:
//! an ignore is inherited by children, and a job shell's `^C` must reach its job. The engine is in a kill-on-close job: a
//! launcher that is killed takes its engine with it.
//!
//! An engine that ends with another code ends the session: its exit code is the launcher's, and a crash (an
//! NTSTATUS-like code) gets a line that names it. The session file is kept; `spidair --session <file>` resumes it.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Command;

use spidair_proctree::{ConsoleEventHold, ProcessTree};
use spidair_tui::app::{HANDOVER_EXIT_CODE, Handover, LAUNCHER_HANDOVER_ENV, ready_marker};

use crate::args::{Args, Mode};
use crate::interactive;

/// The status of a process ended by Ctrl+C (`STATUS_CONTROL_C_EXIT`): an interrupt, not a crash.
const STATUS_CONTROL_C_EXIT: u32 = 0xC000_013A;
/// The first NTSTATUS-like code: a process that crashed has one (`0xC0000005` for an access violation).
const CRASH_CODES_FROM: u32 = 0x8000_0000;
/// The restart's variables, as the engine sets them for its candidate (the version of the build that asked for it).
const RESTART_FROM_VERSION_ENV: &str = "SPIDAIR_RESTART_FROM_VERSION";
/// Set for the continuation run of the restart the agent asked for; a fallback build does not continue that run.
const RESTART_AGENT_ENV: &str = "SPIDAIR_RESTART_AGENT";

/// Whether this run is the one the launcher serves: an interactive engine that has no launcher yet. The engine a launcher
/// starts carries the hand-over variable, so it is not launched again.
pub(crate) fn wanted(args: &Args) -> bool {
    args.launcher_handover.is_none() && args.mode != Some(Mode::Rpc) && interactive::wanted(args)
}

/// Why an engine start is run, which decides what its failure means.
#[derive(Debug, Clone)]
enum Role {
    /// The engine the operator started.
    First,
    /// A restart's candidate; `back_to` is the build that handed over (the fallback).
    Candidate { back_to: PathBuf },
    /// The fallback after a failed candidate: `because` is the candidate's failure, `version` the build it went back to.
    Back {
        because: String,
        version: String,
        session: String,
    },
}

/// One engine start: the program, its arguments, the environment changes the hand-overs made (the engine's own environment
/// is not carried over, so the changes accumulate in order, as a chain of children would have inherited them), and its role.
#[derive(Debug, Clone)]
struct Start {
    program: PathBuf,
    args: Vec<OsString>,
    env: Vec<(OsString, Option<OsString>)>,
    role: Role,
}

/// What one engine run ended with.
struct Finished {
    code: i32,
    /// The engine wrote the ready file (its UI was up).
    ready: bool,
    /// The hand-over the engine wrote, read when the code is [`HANDOVER_EXIT_CODE`].
    handover: Option<io::Result<Handover>>,
}

/// Runs one engine start and reports how it ended. The launcher's real runner spawns a child on this console; the tests
/// script it.
trait Runner {
    /// # Errors
    /// The start is not run (the program cannot be started).
    fn run(&mut self, start: &Start) -> io::Result<Finished>;
}

/// The real runner: a child of this process on this console, in a kill-on-close job, with the hand-over file's path in its
/// environment.
struct ProcessRunner {
    file: PathBuf,
}

impl Runner for ProcessRunner {
    fn run(&mut self, start: &Start) -> io::Result<Finished> {
        let ready = ready_marker(&self.file);
        let _ = fs::remove_file(&ready);
        let mut command = Command::new(&start.program);
        command.args(&start.args).env(LAUNCHER_HANDOVER_ENV, &self.file);
        for (key, value) in &start.env {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        let mut child = command.spawn()?;
        let mut tree = ProcessTree::assign(Some(child.id()));
        let status = child.wait();
        // The engine ended on its own: what it left behind keeps running, as it does on Unix (see `ProcessTree::release`).
        tree.release();
        let code = status?.code().unwrap_or(1);
        let handover = (code == i32::from(HANDOVER_EXIT_CODE)).then(|| Handover::load(&self.file));
        let _ = fs::remove_file(&self.file);
        let ready = ready.exists();
        let _ = fs::remove_file(ready_marker(&self.file));
        Ok(Finished { code, ready, handover })
    }
}

/// How the session ended: the exit code the launcher gives, or a failure it prints (and exits 1 for).
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    Exit(i32),
    Failed(String),
}

/// Runs the engine starts of one session until it ends. `notice` gets each line the launcher prints while it goes on (a
/// failed restart and the build it went back to).
fn supervise(first: Start, runner: &mut impl Runner, notice: &mut impl FnMut(String)) -> Ended {
    let mut start = first;
    loop {
        let outcome = runner.run(&start);
        let (reason, back_to) = match (&start.role, outcome) {
            (
                Role::Back {
                    because,
                    version,
                    session,
                },
                Err(error),
            ) => {
                return Ended::Failed(format!(
                    "spidair: restart failed: {because}; back on {version} also failed: {error}; the session is kept: \
                     spidair --session {session}"
                ));
            }
            (_, Ok(done)) if done.code == i32::from(HANDOVER_EXIT_CODE) => {
                return match done.handover {
                    Some(Ok(handover)) => {
                        start = next_start(&start, handover);
                        continue;
                    }
                    Some(Err(error)) => Ended::Failed(format!("spidair: the restart could not be read: {error}")),
                    None => Ended::Failed("spidair: the engine asked for a restart and wrote no hand-over".to_owned()),
                };
            }
            (Role::Candidate { back_to }, Err(error)) => (
                format!("cannot start {}: {error}", start.program.display()),
                back_to.clone(),
            ),
            (_, Err(error)) => {
                return Ended::Failed(format!(
                    "spidair: cannot start the engine {}: {error}",
                    start.program.display()
                ));
            }
            (Role::Candidate { back_to }, Ok(done)) if !done.ready && done.code != 0 => (
                format!("the new build exited with code {} before it was ready", done.code),
                back_to.clone(),
            ),
            (_, Ok(done)) => return Ended::Exit(done.code),
        };
        let version = version_of(&start.env);
        let session = session_of(&start.args);
        notice(format!("spidair: restart failed: {reason}; back on {version}"));
        let mut env = start.env.clone();
        env.push((OsString::from(RESTART_AGENT_ENV), None));
        start = Start {
            program: back_to,
            args: start.args.clone(),
            env,
            role: Role::Back {
                because: reason,
                version,
                session,
            },
        };
    }
}

/// The start of a restart's candidate: the environment of the engine that handed over, with the hand-over's changes, and
/// the handing-over build as the fallback.
fn next_start(handing_over: &Start, handover: Handover) -> Start {
    let mut env = handing_over.env.clone();
    env.extend(handover.env);
    Start {
        program: handover.program,
        args: handover.args,
        env,
        role: Role::Candidate {
            back_to: handing_over.program.clone(),
        },
    }
}

/// The version the restart's environment names for the build it came from (`unknown` when none does).
fn version_of(env: &[(OsString, Option<OsString>)]) -> String {
    env.iter()
        .rev()
        .find(|(key, _)| key == RESTART_FROM_VERSION_ENV)
        .and_then(|(_, value)| value.as_ref())
        .map_or_else(|| "unknown".to_owned(), |value| value.to_string_lossy().into_owned())
}

/// The session file the arguments resume (`--session <file>`), as text.
fn session_of(args: &[OsString]) -> String {
    args.iter()
        .position(|arg| arg == "--session")
        .and_then(|at| args.get(at + 1))
        .map_or_else(
            || "(unknown)".to_owned(),
            |session| session.to_string_lossy().into_owned(),
        )
}

/// Runs the launcher for `argv` (the process arguments, the program name first) until the session ends, and exits with the
/// engine's exit code. Never returns.
#[expect(
    clippy::exit,
    reason = "the launcher exits with the engine's own code, which may not fit an ExitCode (an NTSTATUS)"
)]
#[expect(
    clippy::print_stderr,
    reason = "the launcher's own messages: a failed start and a crash, printed where the operator reads the console"
)]
pub(crate) fn run(argv: &[OsString]) -> ! {
    let _hold = match ConsoleEventHold::take() {
        Ok(hold) => hold,
        Err(e) => {
            eprintln!("spidair: cannot take the console's control events: {e}");
            std::process::exit(1);
        }
    };
    let file = handover_file();
    let first = Start {
        program: std::env::current_exe().unwrap_or_else(|_| PathBuf::from(&argv[0])),
        args: argv.iter().skip(1).cloned().collect(),
        env: Vec::new(),
        role: Role::First,
    };
    let mut runner = ProcessRunner { file };
    match supervise(first, &mut runner, &mut |line| eprintln!("{line}")) {
        Ended::Exit(code) => {
            if let Some(line) = crash_line(code) {
                eprintln!("{line}");
            }
            std::process::exit(code);
        }
        Ended::Failed(message) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }
}

/// The hand-over file of this launcher: unique to the process, in the temp dir.
fn handover_file() -> PathBuf {
    std::env::temp_dir().join(format!("spidair-handover-{}.json", std::process::id()))
}

/// The line for an engine that crashed: an NTSTATUS-like code, other than an interrupt. Any other exit code is the
/// engine's own, and it printed what it had to say.
fn crash_line(code: i32) -> Option<String> {
    let code = code.cast_unsigned();
    (code >= CRASH_CODES_FROM && code != STATUS_CONTROL_C_EXIT)
        .then(|| format!("spidair: the engine crashed (exit code {code:#010X}); the session file is kept"))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::Path;

    use super::*;

    /// A runner that answers from a script, and records each start it was asked to run.
    struct Scripted {
        answers: VecDeque<io::Result<Finished>>,
        started: Vec<Start>,
    }

    impl Scripted {
        fn new(answers: Vec<io::Result<Finished>>) -> Self {
            Self {
                answers: answers.into(),
                started: Vec::new(),
            }
        }
    }

    impl Runner for Scripted {
        fn run(&mut self, start: &Start) -> io::Result<Finished> {
            self.started.push(start.clone());
            self.answers.pop_front().expect("the script answers every start")
        }
    }

    fn finished(code: i32, ready: bool) -> Finished {
        Finished {
            code,
            ready,
            handover: None,
        }
    }

    /// The engine that asks for a restart into `program`, from a build of version `from`.
    fn hands_over(program: &str, from: &str, env: Vec<(OsString, Option<OsString>)>) -> Finished {
        let mut handover_env = vec![(OsString::from(RESTART_FROM_VERSION_ENV), Some(OsString::from(from)))];
        handover_env.extend(env);
        Finished {
            code: i32::from(HANDOVER_EXIT_CODE),
            ready: true,
            handover: Some(Ok(Handover {
                program: PathBuf::from(program),
                args: vec![OsString::from("--session"), OsString::from("s.jsonl")],
                env: handover_env,
                launcher_file: None,
            })),
        }
    }

    fn first() -> Start {
        Start {
            program: PathBuf::from("old.exe"),
            args: vec![OsString::from("--session"), OsString::from("s.jsonl")],
            env: Vec::new(),
            role: Role::First,
        }
    }

    fn programs(runner: &Scripted) -> Vec<&Path> {
        runner.started.iter().map(|start| start.program.as_path()).collect()
    }

    #[test]
    fn a_candidate_that_cannot_start_goes_back_to_the_previous_build_on_the_same_session() {
        let mut runner = Scripted::new(vec![
            Ok(hands_over("new.exe", "0.2.11", Vec::new())),
            Err(io::Error::other("no such file")),
            Ok(finished(0, true)),
        ]);
        let mut notices = Vec::new();
        let ended = supervise(first(), &mut runner, &mut |line| notices.push(line));
        assert_eq!(ended, Ended::Exit(0));
        assert_eq!(
            programs(&runner),
            [Path::new("old.exe"), Path::new("new.exe"), Path::new("old.exe")]
        );
        assert_eq!(
            notices,
            ["spidair: restart failed: cannot start new.exe: no such file; back on 0.2.11"]
        );
        let back = &runner.started[2];
        assert_eq!(
            back.args, runner.started[1].args,
            "the same resume arguments, the same session"
        );
        assert!(
            back.env
                .iter()
                .any(|(key, value)| key == RESTART_AGENT_ENV && value.is_none()),
            "the fallback runs no continuation"
        );
    }

    #[test]
    fn a_candidate_that_exits_before_it_is_ready_goes_back_to_the_previous_build() {
        let mut runner = Scripted::new(vec![
            Ok(hands_over("new.exe", "0.2.11", Vec::new())),
            Ok(finished(3, false)),
            Ok(finished(0, true)),
        ]);
        let mut notices = Vec::new();
        let ended = supervise(first(), &mut runner, &mut |line| notices.push(line));
        assert_eq!(ended, Ended::Exit(0));
        assert_eq!(
            programs(&runner),
            [Path::new("old.exe"), Path::new("new.exe"), Path::new("old.exe")]
        );
        assert_eq!(
            notices,
            ["spidair: restart failed: the new build exited with code 3 before it was ready; back on 0.2.11"]
        );
    }

    #[test]
    fn a_candidate_that_was_ready_and_later_crashes_keeps_its_exit_code() {
        let crash = 0xC000_0005_u32.cast_signed();
        let mut runner = Scripted::new(vec![
            Ok(hands_over("new.exe", "0.2.11", Vec::new())),
            Ok(finished(crash, true)),
        ]);
        let mut notices = Vec::new();
        let ended = supervise(first(), &mut runner, &mut |line| notices.push(line));
        assert_eq!(
            ended,
            Ended::Exit(crash),
            "a crash of a running build is not a failed restart"
        );
        assert_eq!(notices, Vec::<String>::new());
        assert_eq!(programs(&runner), [Path::new("old.exe"), Path::new("new.exe")]);
    }

    #[test]
    fn a_child_that_ignores_the_handover_variable_ends_the_session_as_before() {
        // An older build runs as a plain engine: it never writes the ready file, and its exit 0 is the session's end.
        let mut runner = Scripted::new(vec![
            Ok(hands_over("older.exe", "0.2.10", Vec::new())),
            Ok(finished(0, false)),
        ]);
        let mut notices = Vec::new();
        let ended = supervise(first(), &mut runner, &mut |line| notices.push(line));
        assert_eq!(ended, Ended::Exit(0));
        assert_eq!(
            notices,
            Vec::<String>::new(),
            "no fallback for a session that ends normally"
        );
        assert_eq!(programs(&runner), [Path::new("old.exe"), Path::new("older.exe")]);
    }

    #[test]
    fn a_restart_that_cannot_start_either_names_the_session_and_exits_with_a_failure() {
        let mut runner = Scripted::new(vec![
            Ok(hands_over("new.exe", "0.2.11", Vec::new())),
            Err(io::Error::other("no such file")),
            Err(io::Error::other("access denied")),
        ]);
        let mut notices = Vec::new();
        let ended = supervise(first(), &mut runner, &mut |line| notices.push(line));
        assert_eq!(
            ended,
            Ended::Failed(
                "spidair: restart failed: cannot start new.exe: no such file; back on 0.2.11 also failed: access denied; \
                 the session is kept: spidair --session s.jsonl"
                    .to_owned()
            )
        );
        assert_eq!(notices.len(), 1);
    }

    #[test]
    fn the_hand_over_changes_accumulate_for_the_next_start() {
        let mut runner = Scripted::new(vec![
            Ok(hands_over(
                "new.exe",
                "0.2.11",
                vec![(OsString::from("SPIDAIR_RESTART_DRAFT"), Some(OsString::from("a")))],
            )),
            Ok(hands_over(
                "newer.exe",
                "0.2.12",
                vec![(OsString::from("SPIDAIR_RESTART_DRAFT"), None)],
            )),
            Ok(finished(0, true)),
        ]);
        let ended = supervise(first(), &mut runner, &mut |_| {});
        assert_eq!(ended, Ended::Exit(0));
        let last = &runner.started[2].env;
        assert_eq!(
            last,
            &[
                (OsString::from(RESTART_FROM_VERSION_ENV), Some(OsString::from("0.2.11"))),
                (OsString::from("SPIDAIR_RESTART_DRAFT"), Some(OsString::from("a"))),
                (OsString::from(RESTART_FROM_VERSION_ENV), Some(OsString::from("0.2.12"))),
                (OsString::from("SPIDAIR_RESTART_DRAFT"), None),
            ]
        );
    }

    #[test]
    fn a_real_child_that_exits_before_it_is_ready_reports_its_code_and_no_ready_file() {
        let file = std::env::temp_dir().join(format!("spidair-launcher-test-{}.json", std::process::id()));
        let mut runner = ProcessRunner { file };
        let start = Start {
            program: std::env::var_os("SystemRoot").map_or_else(
                || PathBuf::from("cmd.exe"),
                |root| PathBuf::from(root).join("System32").join("cmd.exe"),
            ),
            args: vec![OsString::from("/c"), OsString::from("exit 3")],
            env: Vec::new(),
            role: Role::First,
        };
        let done = runner.run(&start).expect("cmd.exe starts");
        assert_eq!(done.code, 3);
        assert!(!done.ready);
        assert!(done.handover.is_none());
    }

    #[test]
    fn a_crash_names_its_exit_code_and_an_interrupt_or_an_engine_exit_does_not() {
        assert_eq!(
            crash_line(0xC000_0005_u32.cast_signed()).as_deref(),
            Some("spidair: the engine crashed (exit code 0xC0000005); the session file is kept")
        );
        assert_eq!(
            crash_line(STATUS_CONTROL_C_EXIT.cast_signed()),
            None,
            "Ctrl+C is an interrupt"
        );
        assert_eq!(crash_line(0), None);
        assert_eq!(crash_line(1), None, "an error exit printed its own line");
        assert_eq!(crash_line(i32::from(HANDOVER_EXIT_CODE)), None);
    }
}
