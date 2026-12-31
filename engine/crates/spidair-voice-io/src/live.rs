//! The device backend of the live session (an `open` without `mic_file`): capture from a source and playback to a sink through
//! the `PipeWire` tools `parec` and `paplay` (the `PulseAudio` protocol that `PipeWire` serves). No audio library is linked, so the
//! helper builds with no native dependency. A null device name is the system default.
//!
//! Capture is a thread that reads raw s16le mono at the capture rate and sends frames of 512 samples to the main loop, paced by
//! the device. Playback is a thread that writes the samples the session takes, so the output is fed in the capture clock.
//!
//! The tools are owned by the session through [`Tool`]: the session kills and reaps them when it closes, so a helper that
//! is closed (voice off) leaves no `parec` or `paplay` behind. A helper that ends in any other way (a signal, a kill, a
//! panic) takes them with it too ([`crate::child`]). Which devices they open is [`crate::route`]'s.

use crate::rig::Msg;
use std::io::{BufRead, Read, Write};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};

/// The capture rate (VM-10): 16 kHz mono.
const RATE_HZ: u32 = 16_000;
/// One capture frame in samples (32 ms at 16 kHz).
const FRAME: usize = 512;
/// The capture tool's latency: without it parec buffers about two seconds and writes nothing until it has them.
const CAPTURE_LATENCY_MS: u32 = 20;
/// The playback tool's latency: a short one, so a sentence starts at once.
const PLAYBACK_LATENCY_MS: u32 = 40;
/// The playback stream's name and client: its own entry in `WirePlumber`'s stream restore, so a saved volume or mute of
/// another `paplay` (the operator's, 2026-12-21: a saved mute on "paplay" silenced the helper) does not apply to it.
pub(crate) const STREAM_NAME: &str = "spidair voice";
const CLIENT_NAME: &str = "spidair-voice";

/// A running tool (`parec` or `paplay`) owned by the session: shared by the thread that reads or writes it and by the
/// session, which stops it.
#[derive(Debug, Clone)]
pub(crate) struct Tool {
    child: Arc<Mutex<Child>>,
    /// The session stopped it: its end is no fault.
    stopped: Arc<AtomicBool>,
}

impl Tool {
    fn new(child: Child) -> Self {
        Self {
            child: Arc::new(Mutex::new(child)),
            stopped: Arc::default(),
        }
    }

    /// Kills the tool and reaps it. Safe to call after it has exited.
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = child.kill();
        let _ = child.wait();
    }

    /// Whether the session stopped the tool.
    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Waits for the tool to exit and returns its status, for the log.
    fn status(&self) -> String {
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        child.wait().map_or_else(|e| e.to_string(), |s| s.to_string())
    }
}

/// Starts capture from `device` (the default source when None). Frames arrive as `Msg::Frame`; when the tool stops, a
/// `Msg::MicFault` with its exit status says so.
///
/// # Errors
/// When the capture tool cannot be started (not installed, or no source).
pub(crate) fn capture(device: Option<&str>, tx: Sender<Msg>) -> Result<Tool, String> {
    record(device, tx, Msg::Frame, |status| {
        Some(Msg::MicFault(format!("parec stopped: {status}")))
    })
}

/// Listens to what `sink` plays, of every program. Frames arrive as `Msg::Room`; its end is no fault: when the device
/// went, the route is looked at again.
///
/// # Errors
/// When the capture tool cannot be started.
pub(crate) fn listen(sink: &str, tx: Sender<Msg>) -> Result<Tool, String> {
    record(Some(&format!("{sink}.monitor")), tx, Msg::Room, |_| None)
}

/// Records `source` beside the capture, as it is before the echo canceller. Frames arrive as `Msg::Plain`.
///
/// # Errors
/// When the capture tool cannot be started.
pub(crate) fn beside(source: &str, tx: Sender<Msg>) -> Result<Tool, String> {
    record(Some(source), tx, Msg::Plain, |_| None)
}

#[expect(
    clippy::excessive_nesting,
    reason = "a worker loop: the nesting is the loop, the receive and the failure branch"
)]
fn record(
    device: Option<&str>,
    tx: Sender<Msg>,
    frame_of: fn(Vec<i16>) -> Msg,
    ended: fn(String) -> Option<Msg>,
) -> Result<Tool, String> {
    let mut child = spawn(
        "parec",
        &raw_args(device, CAPTURE_LATENCY_MS),
        Stdio::null(),
        Stdio::piped(),
    )?;
    let mut stdout = child.stdout.take().ok_or("parec has no output")?;
    let tool = Tool::new(child);
    let thread_tool = tool.clone();
    std::thread::spawn(move || {
        let mut pending: Vec<u8> = Vec::with_capacity(FRAME * 4);
        let mut chunk = [0u8; FRAME * 2];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => pending.extend_from_slice(&chunk[..n]),
            }
            while let Some(frame) = take_frame(&mut pending) {
                if tx.send(frame_of(frame)).is_err() {
                    thread_tool.stop();
                    return;
                }
            }
        }
        // The tool's output ended: its exit status is the reason, so the log says why the microphone stopped.
        if let Some(fault) = end_fault(&thread_tool, ended) {
            let _ = tx.send(fault);
        }
    });
    Ok(tool)
}

/// One frame of raw s16le mono from the front of `pending`, if a whole one is there.
fn take_frame(pending: &mut Vec<u8>) -> Option<Vec<i16>> {
    if pending.len() < FRAME * 2 {
        return None;
    }
    let frame = pending[..FRAME * 2]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    pending.drain(..FRAME * 2);
    Some(frame)
}

/// The event of a tool that ended by itself; none when the session stopped it.
fn end_fault(tool: &Tool, ended: fn(String) -> Option<Msg>) -> Option<Msg> {
    if tool.stopped() {
        return None;
    }
    ended(tool.status())
}

/// The playback side: the samples the session takes go to `paplay` in order.
#[derive(Debug)]
pub(crate) struct Output {
    tx: Sender<Vec<u8>>,
    tool: Tool,
}

impl Output {
    /// Starts playback to `device` (the default sink when None). A `pinned` stream stays on its device: when the device
    /// goes, the stream is not moved to another one. A write that fails stops the tool and sends its exit status as
    /// `Msg::OutputFault`.
    ///
    /// # Errors
    /// When the playback tool cannot be started (not installed, or no sink).
    #[expect(
        clippy::excessive_nesting,
        reason = "a worker loop: the nesting is the loop, the receive and the failure branch"
    )]
    pub(crate) fn open(device: Option<&str>, pinned: bool, faults: Sender<Msg>) -> Result<Self, String> {
        let mut args = raw_args(device, PLAYBACK_LATENCY_MS);
        args.extend([
            format!("--client-name={CLIENT_NAME}"),
            format!("--stream-name={STREAM_NAME}"),
            format!("--property=application.name={CLIENT_NAME}"),
            "--property=media.role=Communication".to_owned(),
        ]);
        if pinned {
            args.push("--property=node.dont-reconnect=true".to_owned());
        }
        let mut child = spawn("paplay", &args, Stdio::piped(), Stdio::null())?;
        let mut stdin = child.stdin.take().ok_or("paplay has no input")?;
        let tool = Tool::new(child);
        let thread_tool = tool.clone();
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            for bytes in rx {
                if stdin.write_all(&bytes).and_then(|()| stdin.flush()).is_err() {
                    if !thread_tool.stopped() {
                        let _ = faults.send(Msg::OutputFault(format!("paplay stopped: {}", thread_tool.status())));
                    }
                    break;
                }
            }
            // The session dropped its sender (closed): paplay drains what it has, then exits.
            drop(stdin);
        });
        Ok(Self { tx, tool })
    }

    /// Queues `samples` (16 kHz, in -1..1) for playback.
    pub(crate) fn write(&self, samples: &[f32]) {
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "clamped to the 16-bit range before the cast"
            )]
            let value = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16;
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        let _ = self.tx.send(bytes);
    }

    /// The tool the output runs on, for the session to stop.
    pub(crate) fn tool(&self) -> &Tool {
        &self.tool
    }
}

/// The arguments of a raw s16le mono stream at the capture rate, on `device` when named, with the tool's latency.
fn raw_args(device: Option<&str>, latency_ms: u32) -> Vec<String> {
    let mut args = vec![
        "--raw".to_owned(),
        "--format=s16le".to_owned(),
        format!("--rate={RATE_HZ}"),
        "--channels=1".to_owned(),
        format!("--latency-msec={latency_ms}"),
    ];
    if let Some(device) = device {
        args.push(format!("--device={device}"));
    }
    args
}

fn spawn(tool: &str, args: &[String], stdin: Stdio, stdout: Stdio) -> Result<Child, String> {
    crate::child::command(tool)
        .and_then(|mut command| {
            command
                .args(args)
                .env("LC_MESSAGES", "C")
                .stdin(stdin)
                .stdout(stdout)
                .stderr(Stdio::null())
                .spawn()
        })
        .map_err(|e| format!("{tool} cannot be started: {e}"))
}

/// Follows the server's device events (`pactl subscribe`): each one that may change the route sends `Msg::Devices`, and
/// their end (the sound server restarted) `Msg::WatchEnded`. `None` when `pactl` cannot be started.
pub(crate) fn watch(tx: Sender<Msg>) -> Option<Tool> {
    let mut child = spawn("pactl", &["subscribe".to_owned()], Stdio::null(), Stdio::piped()).ok()?;
    let stdout = child.stdout.take()?;
    let tool = Tool::new(child);
    let thread_tool = tool.clone();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if crate::route::changes_route(&line) && tx.send(Msg::Devices).is_err() {
                break;
            }
        }
        if !thread_tool.stopped() {
            let _ = tx.send(Msg::WatchEnded);
        }
    });
    Some(tool)
}

#[cfg(test)]
mod tests {
    use super::{FRAME, Msg, Tool, end_fault, take_frame};
    use std::process::{Command, Stdio};

    /// Two whole frames and a piece of the third: every byte once, in order.
    #[test]
    fn frames_are_taken_whole_and_the_piece_waits() {
        let mut bytes: Vec<u8> = (0..FRAME * 2 + 4).map(|i| u8::try_from(i % 256).unwrap()).collect();
        let first = take_frame(&mut bytes).expect("a whole frame");
        assert_eq!(first.len(), FRAME);
        assert_eq!(first[0], i16::from_le_bytes([0, 1]));
        assert_eq!(bytes.len(), 4, "only the second frame's first two samples");
        let mut short = vec![0u8; FRAME * 2 - 1];
        assert!(take_frame(&mut short).is_none(), "one byte short is no frame");
        assert!(take_frame(&mut bytes).is_none(), "no whole frame is not a frame");
        bytes.extend_from_slice(&[0; FRAME * 2 - 4]);
        let second = take_frame(&mut bytes).expect("the rest completes the frame");
        assert_eq!(second.len(), FRAME);
        assert_eq!(bytes, Vec::<u8>::new());
    }

    /// A tool the session stopped is no fault; one that ended is its status.
    #[test]
    fn a_stopped_tool_is_no_fault_and_one_that_ended_says_why() {
        let ended = |status: String| Some(Msg::MicFault(status));
        let child = Command::new("sleep").arg("30").stdout(Stdio::null()).spawn().unwrap();
        let tool = Tool::new(child);
        assert!(
            end_fault(&tool, ended).is_some(),
            "a tool that ends by itself is a fault"
        );
        tool.stop();
        assert!(end_fault(&tool, ended).is_none(), "a stopped tool is no fault");
        let _ = child;
    }
}
