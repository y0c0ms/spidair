//! Runs one hook command: `sh -c` in the agent's cwd (Git Bash or `cmd /C` on Windows, see [`platform`]), stdin fed
//! from memory, output kept to 64 KiB per stream, and a deadline after which the command's process group is killed.

use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::platform;
use spidair_proctree::ProcessTree;

/// Most output kept per stream; the rest is read and dropped, so a chatty hook never blocks on a full pipe.
const CAP: usize = 64 * 1024;
/// How long the output is awaited after the command ended (a stray grandchild cannot hold the pipes for long).
const DRAIN: Duration = Duration::from_secs(1);
/// How often the deadline is checked.
const POLL: Duration = Duration::from_millis(10);

/// What a hook command produced.
pub(crate) struct Finished {
    /// The exit status; `None` when the command was killed by a signal or could not be waited for.
    pub(crate) status: Option<ExitStatus>,
    /// Stdout, up to [`CAP`] bytes.
    pub(crate) stdout: Vec<u8>,
    /// Stderr, up to [`CAP`] bytes.
    pub(crate) stderr: Vec<u8>,
    /// True when the deadline passed and the command was killed.
    pub(crate) timed_out: bool,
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
    Ok(Finished {
        status,
        stdout: collect(stdout),
        stderr: collect(stderr),
        timed_out,
    })
}

/// Reads `pipe` on its own thread; the result arrives on the returned channel once the pipe closes.
fn capture(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let room = CAP - kept.len();
                    kept.extend_from_slice(&chunk[..n.min(room)]);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = tx.send(kept);
    });
    rx
}

/// The captured bytes, or nothing when the stream was not piped or did not close in time.
fn collect(rx: Option<mpsc::Receiver<Vec<u8>>>) -> Vec<u8> {
    rx.and_then(|rx| rx.recv_timeout(DRAIN).ok()).unwrap_or_default()
}
