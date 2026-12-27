//! Runs one hook command: `sh -c` in the agent's cwd (Git Bash or `cmd /C` on Windows, see [`platform`]), stdin fed
//! from memory, output kept to 64 KiB per stream, and a deadline after which the command's process group is killed.

use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::platform;
use spidair_proctree::ProcessTree;

/// Most output kept per stream; the rest is read and dropped, so a chatty hook never blocks on a full pipe.
const CAP: usize = 64 * 1024;
/// How long the end of the output is awaited after the command ended: a program it left behind can hold a pipe open for as long
/// as it runs. What was read until then is kept.
const DRAIN: Duration = Duration::from_secs(1);
/// How often the deadline is checked.
const POLL: Duration = Duration::from_millis(10);

/// What a hook command produced.
pub(crate) struct Finished {
    /// The exit status; `None` when the command was killed by a signal or could not be waited for.
    pub(crate) status: Option<ExitStatus>,
    pub(crate) stdout: Captured,
    pub(crate) stderr: Captured,
    /// True when the deadline passed and the command was killed.
    pub(crate) timed_out: bool,
}

/// What was read of one stream.
#[derive(Debug, Default, Clone)]
pub(crate) struct Captured {
    /// Up to [`CAP`] bytes.
    pub(crate) bytes: Vec<u8>,
    /// More than [`CAP`] bytes came: the rest is not in `bytes`.
    pub(crate) cut: bool,
    /// The stream reached its end. False when a program the command left behind still holds it open.
    pub(crate) closed: bool,
}

/// Runs `command` through the platform shell in `cwd` with `input` on stdin, for at most `timeout`.
pub(crate) fn run(command: &str, cwd: &Path, input: &[u8], timeout: Duration) -> io::Result<Finished> {
    let mut cmd = platform::shell(command);
    cmd.current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    platform::own_group(&mut cmd);
    let mut child = cmd.spawn()?;
    let tree = ProcessTree::assign(Some(child.id()));
    if let Some(mut stdin) = child.stdin.take() {
        let input = platform::stdin_bytes(input);
        // Detached: a command that never reads its stdin must not hold the turn. Its pipe closing ends the write.
        thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let stdout = child.stdout.take().map(capture);
    let stderr = child.stderr.take().map(capture);
    let deadline = Instant::now() + timeout;
    let (status, timed_out) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (Some(status), false),
            Ok(None) => {}
            Err(_) => break (None, false),
        }
        if Instant::now() >= deadline {
            platform::kill_tree(&mut child, &tree);
            break (child.wait().ok(), true);
        }
        thread::sleep(POLL);
    };
    // Whatever is left of the group (a backgrounded grandchild) goes too, so the pipes close.
    platform::kill_tree(&mut child, &tree);
    let until = Instant::now() + DRAIN;
    Ok(Finished {
        status,
        stdout: collect(stdout, until),
        stderr: collect(stderr, until),
        timed_out,
    })
}

/// Reads `pipe` on its own thread into the returned buffer, which holds what was read so far at any moment.
fn capture(mut pipe: impl Read + Send + 'static) -> Arc<Mutex<Captured>> {
    let shared = Arc::new(Mutex::new(Captured::default()));
    let sink = Arc::clone(&shared);
    thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let mut kept = sink.lock().unwrap_or_else(PoisonError::into_inner);
                    let room = CAP - kept.bytes.len();
                    kept.bytes.extend_from_slice(&chunk[..n.min(room)]);
                    kept.cut |= n > room;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        sink.lock().unwrap_or_else(PoisonError::into_inner).closed = true;
    });
    shared
}

/// What was read of the stream by its end, or by `until` when it is still open then.
fn collect(stream: Option<Arc<Mutex<Captured>>>, until: Instant) -> Captured {
    let Some(stream) = stream else {
        return Captured::default();
    };
    loop {
        let kept = stream.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if kept.closed || Instant::now() >= until {
            return kept;
        }
        thread::sleep(POLL);
    }
}
