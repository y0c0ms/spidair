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
    /// Reading it failed: what the command wrote is not known.
    pub(crate) failed: bool,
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
        let failed = loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break false,
                Ok(n) => {
                    let mut kept = sink.lock().unwrap_or_else(PoisonError::into_inner);
                    let room = CAP - kept.bytes.len();
                    kept.bytes.extend_from_slice(&chunk[..n.min(room)]);
                    kept.cut |= n > room;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break true,
            }
        };
        let mut kept = sink.lock().unwrap_or_else(PoisonError::into_inner);
        kept.failed = failed;
        kept.closed = !failed;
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
        if kept.closed || kept.failed || Instant::now() >= until {
            return kept;
        }
        thread::sleep(POLL);
    }
}

#[cfg(test)]
mod read_error_tests {
    use std::io::{self, Read};
    use std::process::Command;
    use std::time::{Duration, Instant};

    use super::{Finished, capture, collect};
    use crate::reply::{self, Problem};

    /// Gives `text`, then fails.
    struct Broken(&'static [u8]);

    impl Read for Broken {
        fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Err(io::Error::other("the pipe broke"));
            }
            let text = std::mem::take(&mut self.0);
            into[..text.len()].copy_from_slice(text);
            Ok(text.len())
        }
    }

    /// Is interrupted once, then gives `text` and ends.
    struct Interrupted(bool, &'static [u8]);

    impl Read for Interrupted {
        fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
            if !std::mem::replace(&mut self.0, true) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let text = std::mem::take(&mut self.1);
            into[..text.len()].copy_from_slice(text);
            Ok(text.len())
        }
    }

    /// The answer of a command that exited with 0 and whose stdout is what `pipe` gives.
    fn answer(pipe: impl Read + Send + 'static) -> Result<bool, String> {
        let status = Command::new(if cfg!(windows) { "cmd" } else { "true" })
            .args(if cfg!(windows) { &["/C", "exit 0"][..] } else { &[] })
            .status()
            .expect("a command");
        let start = Instant::now();
        let stdout = collect(Some(capture(pipe)), start + Duration::from_secs(20));
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "a failed read is not waited out"
        );
        let done = Finished {
            status: Some(status),
            stdout,
            stderr: super::Captured::default(),
            timed_out: false,
        };
        match reply::read(&done, Duration::from_secs(30)) {
            Ok(reply) => Ok(reply.refuses()),
            Err(Problem::Unreadable(why)) => Err(why),
            Err(Problem::Failed(why)) => panic!("the hook's own error: {why}"),
        }
    }

    #[test]
    fn a_read_that_fails_is_no_answer() {
        assert_eq!(answer(Broken(b"")), Err("stdout could not be read".to_owned()));
        assert_eq!(
            answer(Broken(br#"{"decision":"bl"#)),
            Err("stdout could not be read".to_owned())
        );
        // A whole object was read: it is the answer.
        assert_eq!(answer(Broken(br#"{"decision":"block"}"#)), Ok(true));
    }

    #[test]
    fn an_interrupted_read_is_tried_again() {
        assert_eq!(answer(Interrupted(false, br#"{"decision":"block"}"#)), Ok(true));
    }
}
