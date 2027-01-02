//! Rig tests of the helper (design 19.1, 19.2; VM-170, VM-171, VM-173, F1, F2). The helper runs with `--rig`, with recorded
//! input and null sinks. No device is opened: the child gets an empty PATH and audio server addresses that do not exist,
//! so an attempt to open one fails and is reported as an `error` or `device` event, which the tests reject.

#![expect(
    clippy::expect_used,
    reason = "a rig test that cannot set up its fixture fails with the message"
)]

mod aec;
mod barge;
mod dictate;
mod down;
mod echo_path;
mod fixtures;
mod his_voice;
mod live_route;
mod measure;
mod mic_file;
mod null_sink;
mod orphans;
mod p3;
mod p3_measure;
mod quick;
mod race;
mod services;
mod shut;
mod speakers;
mod spike;
mod stdin;
mod stop;
mod window;

use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// The helper binary built for this test run (cargo's path at compile time).
pub const HELPER: &str = env!("CARGO_BIN_EXE_spidair-voice-io");
/// The helper binary for this run: the path nextest sets at run time (inside an archive, the remapped path where the
/// archive was extracted), else the path cargo built.
pub fn helper() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair-voice-io")
        .or_else(|| std::env::var_os("CARGO_BIN_EXE_spidair-voice-io"))
        .map_or_else(|| PathBuf::from(HELPER), PathBuf::from)
}
/// How long a test waits for one event.
pub const WAIT: Duration = Duration::from_secs(20);

/// A helper process in rig mode, with its events read on a thread.
pub struct Rig {
    child: Child,
    stdin: Option<ChildStdin>,
    events: Receiver<Value>,
    pending: Vec<Value>,
}

impl Rig {
    /// Starts the helper with `--rig` in an empty environment for audio. Its stderr goes to `dir/stderr.log`.
    pub fn start(dir: &Path) -> Self {
        Self::start_with_env(dir, &[])
    }

    /// As `start`, with extra environment variables for the helper (the rig's echo gain in the measurement).
    pub fn start_with_env(dir: &Path, extra: &[(&str, String)]) -> Self {
        let no_bin = dir.join("no-bin");
        std::fs::create_dir_all(&no_bin).expect("create an empty PATH folder");
        let stderr = File::create(dir.join("stderr.log")).expect("create the stderr log");
        let mut command = Command::new(helper());
        command
            .arg("--rig")
            .env("PATH", &no_bin)
            .env("PULSE_SERVER", format!("unix:{}", dir.join("no-pulse").display()))
            .env("PIPEWIRE_REMOTE", dir.join("no-pipewire"))
            .env("XDG_RUNTIME_DIR", dir);
        for (key, value) in extra {
            command.env(key, value);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr))
            .spawn()
            .expect("spawn the helper");
        let stdout = child.stdout.take().expect("helper stdout");
        let stdin = child.stdin.take();
        let (tx, events) = mpsc::channel();
        std::thread::spawn(move || forward_events(stdout, &tx));
        Self {
            child,
            stdin,
            events,
            pending: Vec::new(),
        }
    }

    /// The helper's process id (the measurement reads its CPU time).
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Sends one command as a JSON line.
    pub fn send(&mut self, command: &Value) {
        if let Some(stdin) = self.stdin.as_mut() {
            let _ = writeln!(stdin, "{command}");
            let _ = stdin.flush();
        }
    }

    /// The next event named `ev`: one read earlier, or the next one within `timeout`.
    pub fn wait_for(&mut self, ev: &str, timeout: Duration) -> Option<Value> {
        if let Some(i) = self.pending.iter().position(|v| v["ev"] == ev) {
            return Some(self.pending.remove(i));
        }
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            match self.events.recv_timeout(left) {
                Ok(v) if v["ev"] == ev => return Some(v),
                Ok(v) => self.pending.push(v),
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    /// The next event in the order the helper wrote it (one read earlier first), or none within `timeout`.
    pub fn next_event(&mut self, timeout: Duration) -> Option<Value> {
        if self.pending.is_empty() {
            return self.events.recv_timeout(timeout).ok();
        }
        Some(self.pending.remove(0))
    }

    /// Every event that arrives until the helper's output ends or `timeout` passes.
    pub fn drain(&mut self, timeout: Duration) -> Vec<Value> {
        let deadline = Instant::now() + timeout;
        let mut out = std::mem::take(&mut self.pending);
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.events.recv_timeout(left) {
                Ok(v) => out.push(v),
                Err(_) => break,
            }
        }
        out
    }

    /// Writes raw bytes to the helper's stdin and a newline (the test sends what is not text).
    pub fn send_raw(&mut self, bytes: &[u8]) {
        if let Some(stdin) = self.stdin.as_mut() {
            let _ = stdin.write_all(bytes);
            let _ = stdin.write_all(b"\n");
            let _ = stdin.flush();
        }
    }

    /// The helper's exit code, when it exits within `timeout`.
    pub fn exit_code(&mut self, timeout: Duration) -> Option<i32> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = self.child.try_wait() {
                return status.code();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }

    /// Sends `close`, ends the input and waits for the exit. Returns whether the helper exited in `timeout`.
    pub fn finish(&mut self, timeout: Duration) -> bool {
        self.send(&json!({"cmd": "close"}));
        self.stdin = None;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    /// The helper's stderr, for a failure message.
    pub fn stderr(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("stderr.log")).unwrap_or_default()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Sends each stdout line of the helper, parsed as JSON, to the test thread until the output ends.
fn forward_events(stdout: ChildStdout, tx: &Sender<Value>) {
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        let value: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        if tx.send(value).is_err() {
            break;
        }
    }
}

/// An `open` command: the defaults of design 4.2 with the test's fields added.
#[must_use]
pub fn open_cmd(extra: &Value) -> Value {
    let mut open = json!({
        "cmd": "open",
        "device_in": null,
        "device_out": null,
        "mode": "open_mic",
        "silence_ms": 1000
    });
    if let (Some(base), Some(more)) = (open.as_object_mut(), extra.as_object()) {
        for (key, value) in more {
            base.insert(key.clone(), value.clone());
        }
    }
    open
}

/// Holds the push-to-talk key down. A test that speaks through an `open_mic` with no canceller probe (`aec` missing) is in
/// push to talk (SHOULD 3), which forwards the mic only while the key is down.
pub fn hold_ptt(rig: &mut Rig) {
    rig.send(&json!({"cmd": "ptt", "down": true}));
}

/// The events that name a device or a fault of the helper: any of them means something tried to open a device.
#[must_use]
pub fn device_faults(events: &[Value]) -> Vec<Value> {
    events
        .iter()
        .filter(|v| v["ev"] == "device" || v["ev"] == "error")
        .cloned()
        .collect()
}

/// nextest sets `NEXTEST_BIN_EXE_<name>` at run time: inside an archive, the remapped path where the archive was
/// extracted. The path built at compile time (`HELPER`) need not exist there: the windows-gnu CI job (run 50586852605)
/// ran the tests from an archive and could not spawn the helper at the compile-time path.
#[test]
fn helper_path_is_the_one_the_run_sets() {
    assert!(helper().is_file(), "the helper exists at {}", helper().display());
    if let Some(run_time) = std::env::var_os("NEXTEST_BIN_EXE_spidair-voice-io") {
        assert_eq!(Path::new(&run_time), helper().as_path(), "the helper path the run sets");
    }
}
