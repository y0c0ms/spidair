//! No tool of the helper outlives it, however the helper ends (24 Dec 2026: `pactl subscribe` processes stayed for hours
//! and held the machine's build slots). The stand-ins never read or write their pipes, so no broken pipe can end them:
//! only the helper's end does. Each stand-in carries `FAKE` in its environment, which is how every process of a test is
//! found, and killed when the test fails. A test that is itself killed leaves the helper with a closed input, and the
//! stand-ins end after a minute in any case.

#![cfg(target_os = "linux")]

use super::{Rig, WAIT, helper, open_cmd};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

/// How long after the helper's end a tool may still be there.
const GONE: Duration = Duration::from_secs(2);

/// `stay name`: says it runs, then stays, holding its pipes and reading none.
const STAY: &str = r#"#!/bin/sh
stay() { echo $$ > "$FAKE/$1.tmp"; mv "$FAKE/$1.tmp" "$FAKE/$1.pid"; exec sleep 60; }
"#;

const PACTL: &str = r#"case "$*" in
  "-f json list sinks") cat "$FAKE/sinks.json" ;;
  "list short sources") printf '1\tmic\n' ;;
  get-default-sink) echo desk ;;
  get-default-source) echo mic ;;
  load-module*) stay load-module ;;
  subscribe) stay subscribe ;;
esac
"#;

const OPEN: &str = r#"{"cmd":"open","device_in":null,"device_out":null,"mode":"open_mic","silence_ms":1000}"#;

/// A helper with its stand-in tools.
struct Fake {
    dir: tempfile::TempDir,
    helper: Child,
    /// Where the commands are written: the helper's input, or the engine's.
    input: Option<ChildStdin>,
    /// The process between the test and the helper's input, when the test ends an engine.
    engine: Option<Child>,
}

impl Fake {
    /// Starts the helper with `form` as the output's form factor (a speaker makes it load the echo canceller, which
    /// stays). With `engine`, the helper's input comes from a process of its own.
    fn new(form: &str, engine: bool, env: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().expect("a temp folder");
        for (name, script) in [
            ("pactl", PACTL),
            ("pw-cli", "stay pw-cli\n"),
            ("parec", "stay parec\n"),
            ("paplay", "stay paplay\n"),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("{STAY}{script}")).expect("write a stand-in");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("make it runnable");
        }
        // First in PATH, what is no program of a tool's name: a file that cannot be run, a folder. Both are passed over.
        let decoys = dir.path().join("decoys");
        std::fs::create_dir_all(decoys.join("parec")).expect("a folder of a tool's name");
        std::fs::write(decoys.join("pactl"), "").expect("a file that is no program");
        let sinks = format!(r#"[{{"name":"desk","properties":{{"device.form_factor":"{form}"}}}}]"#);
        std::fs::write(dir.path().join("sinks.json"), sinks).expect("write the sinks");
        let mut engine = engine.then(|| {
            Command::new("cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .expect("spawn the engine's stand-in")
        });
        let (stdin, input) = match engine.as_mut() {
            Some(engine) => {
                let out = engine.stdout.take().expect("its output");
                (Stdio::from(out), engine.stdin.take())
            }
            None => (Stdio::piped(), None),
        };
        // The shell leaves the helper with a file open (as a build slot's lock was): no tool may get it.
        let mut command = Command::new("sh");
        command
            .args(["-c", r#"exec 9>"$FAKE/held"; exec "$0" --rig"#])
            .arg(helper())
            .env(
                "PATH",
                format!("{}:{}:/usr/bin:/bin", decoys.display(), dir.path().display()),
            )
            .env("FAKE", dir.path())
            .env("XDG_RUNTIME_DIR", dir.path())
            .envs(env.iter().copied())
            .stdin(stdin)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut helper = command.spawn().expect("spawn the helper");
        // The command holds the other end of the engine's pipe until it is dropped.
        drop(command);
        let input = input.or_else(|| helper.stdin.take());
        let mut fake = Self {
            dir,
            helper,
            input,
            engine,
        };
        fake.send(OPEN);
        fake
    }

    fn send(&mut self, command: &str) {
        let input = self.input.as_mut().expect("the input is open");
        writeln!(input, "{command}").expect("write a command");
    }

    /// Waits until each of `tools` runs.
    fn running(&self, tools: &[&str]) {
        let deadline = Instant::now() + WAIT;
        for tool in tools {
            let file = self.dir.path().join(format!("{tool}.pid"));
            while !file.exists() {
                assert!(Instant::now() < deadline, "{tool} runs");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    /// Every process of this test but the engine's stand-in: its id and command line.
    fn processes(&self) -> Vec<(u32, String)> {
        let mark = format!("FAKE={}", self.dir.path().display());
        std::fs::read_dir("/proc")
            .expect("/proc")
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
                let environ = std::fs::read(entry.path().join("environ")).ok()?;
                environ.split(|b| *b == 0).find(|var| *var == mark.as_bytes())?;
                let line = std::fs::read(entry.path().join("cmdline")).ok()?;
                Some((pid, String::from_utf8_lossy(&line).replace('\0', " ").trim().to_owned()))
            })
            .collect()
    }

    /// The helper ends within `GONE` of now, and so does every process it started.
    fn nothing_is_left(&mut self) {
        let deadline = Instant::now() + GONE;
        loop {
            let ended = self.helper.try_wait().expect("the helper's state").is_some();
            let left = self.processes();
            if ended && left.is_empty() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{} s after the end: the helper {}, still running: {left:?}",
                GONE.as_secs(),
                if ended { "ended" } else { "runs" }
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn signal(&self, signal: &str) {
        kill(signal, self.helper.id());
    }
}

fn kill(signal: &str, pid: u32) {
    let _ = Command::new("kill")
        .args(["-s", signal, &pid.to_string()])
        .stderr(Stdio::null())
        .status();
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = self.helper.kill();
        let _ = self.helper.wait();
        if let Some(mut engine) = self.engine.take() {
            let _ = engine.kill();
            let _ = engine.wait();
        }
        for (pid, _) in self.processes() {
            kill("KILL", pid);
        }
    }
}

/// A helper with a mic, a speaker and the device watch running.
fn listening(engine: bool, env: &[(&str, &str)]) -> Fake {
    let fake = Fake::new("headset", engine, env);
    fake.running(&["parec", "paplay", "subscribe"]);
    fake
}

#[test]
fn a_closed_input_leaves_no_tool() {
    let mut fake = listening(false, &[]);
    fake.input = None;
    fake.nothing_is_left();
}

#[test]
fn voice_off_leaves_no_tool() {
    let mut fake = listening(false, &[]);
    fake.send(r#"{"cmd":"close"}"#);
    fake.input = None;
    fake.nothing_is_left();
}

#[test]
fn a_hang_up_an_interrupt_or_a_termination_signal_leaves_no_tool() {
    for signal in ["HUP", "INT", "TERM"] {
        let mut fake = listening(false, &[]);
        fake.signal(signal);
        fake.nothing_is_left();
    }
}

#[test]
fn a_killed_helper_leaves_no_tool() {
    let mut fake = listening(false, &[]);
    fake.signal("KILL");
    fake.nothing_is_left();
}

#[test]
fn a_helper_that_panics_leaves_no_tool() {
    let mut fake = listening(false, &[("SPIDAIR_RIG_PANIC", "1")]);
    fake.send(r#"{"cmd":"rig_suspend"}"#);
    fake.nothing_is_left();
    let status = fake.helper.wait().expect("the helper ended");
    assert_eq!(status.code(), Some(101), "it ended by the panic");
}

#[test]
fn a_killed_engine_leaves_no_helper_and_no_tool() {
    let mut fake = listening(true, &[]);
    let engine = fake.engine.as_mut().expect("the engine's stand-in");
    engine.kill().expect("kill the engine");
    engine.wait().expect("reap it");
    fake.nothing_is_left();
}

/// A `pactl` that does not answer (a sound server that hangs) holds the helper: a kill ends both.
#[test]
fn a_helper_killed_while_pactl_hangs_leaves_no_tool() {
    let mut fake = Fake::new("speaker", false, &[]);
    // The canceller of `pw-cli` never shows up here, so the server's own is asked for.
    fake.running(&["pw-cli", "load-module"]);
    fake.signal("KILL");
    fake.nothing_is_left();
}

/// The canceller runs in a client of the sound server: it is gone with the helper.
#[test]
fn a_killed_helper_takes_its_canceller_with_it() {
    let mut fake = Fake::new("speaker", false, &[]);
    fake.running(&["pw-cli"]);
    fake.signal("KILL");
    fake.nothing_is_left();
}

#[test]
fn a_tool_gets_no_open_file_of_the_helper() {
    let fake = listening(false, &[]);
    let held: PathBuf = fake.dir.path().join("held");
    let holds = |pid: u32| std::fs::read_link(format!("/proc/{pid}/fd/9")).is_ok_and(|to| to == held);
    assert!(holds(fake.helper.id()), "control: the helper has the file open");
    // A tool writes its pid file before it becomes `sleep`: wait for the three of them.
    let deadline = Instant::now() + WAIT;
    let tools = loop {
        let tools: Vec<(u32, String)> = fake
            .processes()
            .into_iter()
            .filter(|(_, line)| line.starts_with("sleep "))
            .collect();
        if tools.len() >= 3 || Instant::now() >= deadline {
            break tools;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(tools.len() >= 3, "the mic, the speaker and the watch: {tools:?}");
    for (pid, line) in tools {
        for standard in 0..3 {
            let open = std::fs::read_link(format!("/proc/{pid}/fd/{standard}"));
            assert!(open.is_ok(), "{line}: the standard stream {standard} is open");
        }
        let extra: Vec<String> = std::fs::read_dir(format!("/proc/{pid}/fd"))
            .expect("the tool's open files")
            .filter_map(Result::ok)
            .filter(|fd| !matches!(fd.file_name().to_str(), Some("0" | "1" | "2")))
            .filter_map(|fd| std::fs::read_link(fd.path()).ok())
            .map(|to| to.display().to_string())
            .filter(|to| to == &held.display().to_string() || to.starts_with("pipe:") || to.starts_with("socket:"))
            .collect();
        assert_eq!(extra, Vec::<String>::new(), "{line}");
    }
}

/// The helper's binary starts a tool only while the one that asked is its parent: a helper that ended first would never
/// end the tool.
#[test]
fn a_tool_of_a_helper_that_is_gone_is_not_started() {
    let start = |of: u32| {
        Command::new(helper())
            .args(["--tool-of", &of.to_string(), "/bin/sh", "-c", "echo started >&2"])
            .output()
            .expect("run the helper's binary")
    };
    let gone = start(1);
    assert_eq!((gone.status.code(), gone.stderr.as_slice()), (Some(127), &b""[..]));
    let here = start(std::process::id());
    assert_eq!(
        (here.status.code(), here.stderr.as_slice()),
        (Some(0), &b"started\n"[..])
    );
}

/// A tool that is not installed is named when voice opens, as a tool that cannot start, not as one that stopped.
#[test]
fn a_tool_that_is_not_installed_is_named_when_voice_opens() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&serde_json::json!({})));
    for (kind, tool) in [("no_input", "parec"), ("no_output", "paplay")] {
        let error = rig.wait_for("error", WAIT).expect("an error");
        assert_eq!(
            (error["kind"].as_str(), error["detail"].as_str()),
            (
                Some(kind),
                Some(format!("{tool} cannot be started: No such file or directory (os error 2)").as_str())
            )
        );
    }
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}
