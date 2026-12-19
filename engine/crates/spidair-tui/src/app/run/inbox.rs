//! How the UI thread waits for work. Everything it reacts to goes through one [`Outbox`]/[`Inbox`] pair: the
//! forwarding tasks and the terminal input send into one channel, and each send wakes the waiting thread.
//!
//! Unix: the UI thread sleeps in one poll over the terminal input, SIGWINCH and the channel's waker, so a key costs one
//! wake-up (there is no input thread to hand the event over). Other platforms keep a thread that reads the terminal
//! input and sends it into the same channel.

use std::io;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

#[cfg(not(unix))]
use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
#[cfg(not(unix))]
use std::thread;

use crossterm::event;

use super::Msg;

/// Sends to the UI thread and wakes it.
#[cfg(unix)]
#[derive(Clone)]
pub(in crate::app) struct Outbox {
    tx: Sender<Msg>,
    wake: std::sync::Arc<mio::Waker>,
    /// Set while the terminal keys are not read (see [`InputGate::park`]).
    paused: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(unix)]
impl Outbox {
    /// Queues `msg` and wakes the UI thread; false when the UI thread is gone.
    pub(in crate::app) fn send(&self, msg: Msg) -> bool {
        let queued = self.tx.send(msg).is_ok();
        // A failed wake leaves the message queued; the UI thread then runs at its next deadline or input.
        self.wake.wake().ok();
        queued
    }
}

/// Sends to the UI thread.
#[cfg(not(unix))]
#[derive(Clone)]
pub(in crate::app) struct Outbox {
    tx: Sender<Msg>,
}

#[cfg(not(unix))]
impl Outbox {
    /// Queues `msg`; false when the UI thread is gone.
    pub(in crate::app) fn send(&self, msg: Msg) -> bool {
        self.tx.send(msg).is_ok()
    }
}

/// The UI thread's side: [`Inbox::wait`] returns what arrived.
pub(in crate::app) struct Inbox {
    rx: Receiver<Msg>,
    #[cfg(unix)]
    wait: unix::Wait,
}

/// The channel and, on unix, the poll over the terminal input. Called on the UI thread's setup, before the terminal
/// is entered.
#[cfg(unix)]
pub(in crate::app) fn channel_pair() -> io::Result<(Outbox, Inbox)> {
    build(true)
}

/// The channel; the terminal input is read by a thread that [`start_input`] starts.
#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the unix channel_pair can fail: the poll and the tty open"
)]
pub(in crate::app) fn channel_pair() -> io::Result<(Outbox, Inbox)> {
    let (tx, rx) = channel();
    Ok((Outbox { tx }, Inbox { rx }))
}

/// The channel with the terminal input polled (`tty`) or not: tests have no terminal.
#[cfg(unix)]
fn build(tty: bool) -> io::Result<(Outbox, Inbox)> {
    let (tx, rx) = channel();
    let paused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (wait, wake) = unix::Wait::new(tty, std::sync::Arc::clone(&paused))?;
    Ok((Outbox { tx, wake, paused }, Inbox { rx, wait }))
}

/// The handle that stops the terminal input from being read while the engine is handed over or checked (a restart), or
/// while an external editor runs (Ctrl+G). Unix has no input thread: the UI thread polls the terminal itself, and while
/// it is parked it reads nothing, so the keys wait in the terminal's input buffer for whoever reads it next.
#[cfg(unix)]
pub(in crate::app) struct InputGate {
    paused: std::sync::Arc<std::sync::atomic::AtomicBool>,
    wake: std::sync::Arc<mio::Waker>,
}

#[cfg(unix)]
impl InputGate {
    /// Stops reading the terminal until [`InputGate::resume`]: keys typed meanwhile are not taken by this process.
    pub(in crate::app) fn park(&self) {
        self.paused.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Reads the terminal again, at once when keys waited meanwhile.
    pub(in crate::app) fn resume(&self) {
        self.paused.store(false, std::sync::atomic::Ordering::SeqCst);
        self.wake.wake().ok();
    }
}

/// The input thread's orders: stop reading the terminal (an external editor takes it) or go on.
#[cfg(not(unix))]
enum Gate {
    Park,
    Resume,
}

/// How long the input thread waits for a key before it looks at its [`Gate`] again.
#[cfg(not(unix))]
const POLL: Duration = Duration::from_millis(50);

/// How long the input thread waits for the next event of a burst (see [`read_burst`]). Crossterm's zero-timeout poll
/// stops at the first key release it ignores, so the poll needs a few milliseconds to see the rest of a paste.
#[cfg(not(unix))]
const BURST_GAP: Duration = Duration::from_millis(5);
/// How long the input thread waits after an Enter for the next event: a terminal can send a pasted block in pieces, and
/// a piece can end on a newline.
#[cfg(not(unix))]
const PASTE_GAP: Duration = Duration::from_millis(20);
/// How long the input thread waits for the next event while a bracketed paste is open (its end marker has not come): a
/// terminal sends a paste in pieces, and a piece can come a while after the last. Past this the paste is taken as it is.
#[cfg(not(unix))]
const PASTE_STALL: Duration = Duration::from_millis(500);

/// The input thread's handle: [`InputGate::park`] makes it stop reading the terminal and returns once it has; nothing
/// reads the terminal until [`InputGate::resume`].
#[cfg(not(unix))]
pub(in crate::app) struct InputGate {
    gate: Sender<Gate>,
    parked: Receiver<()>,
}

#[cfg(not(unix))]
impl InputGate {
    /// Waits until the input thread is parked. When the thread has already ended, nothing reads anyway.
    pub(in crate::app) fn park(&self) {
        if self.gate.send(Gate::Park).is_ok() {
            self.parked.recv().ok();
        }
    }

    /// Lets the input thread read again.
    pub(in crate::app) fn resume(&self) {
        self.gate.send(Gate::Resume).ok();
    }
}

/// Starts the thread that reads the terminal input, where a thread has to (non-unix; unix polls it in
/// [`Inbox::wait`]). Call once the terminal is set up.
#[cfg(unix)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the non-unix start_input can fail: the thread spawn"
)]
pub(in crate::app) fn start_input(out: &Outbox) -> io::Result<InputGate> {
    Ok(InputGate {
        paused: std::sync::Arc::clone(&out.paused),
        wake: std::sync::Arc::clone(&out.wake),
    })
}

/// Starts the thread that reads the terminal input (non-unix). Call once the terminal is set up.
#[cfg(not(unix))]
pub(in crate::app) fn start_input(out: &Outbox) -> io::Result<InputGate> {
    let (gate, gate_rx) = channel();
    let (parked_tx, parked) = channel();
    let out = out.clone();
    thread::Builder::new()
        .name("spidair-input".into())
        .spawn(move || read_input(&out, &gate_rx, &parked_tx))?;
    Ok(InputGate { gate, parked })
}

impl Inbox {
    /// Everything queued so far, without waiting and without reading the terminal (the boot animation reads its own
    /// keys).
    pub(in crate::app) fn queued(&mut self) -> Vec<Msg> {
        self.rx.try_iter().collect()
    }

    /// Blocks until a message is queued, terminal input arrives or `timeout` passes (forever when `None`), then
    /// returns everything that is ready: the queued messages in order, then the terminal events.
    #[cfg(unix)]
    pub(in crate::app) fn wait(&mut self, timeout: Option<Duration>) -> io::Result<Vec<Msg>> {
        self.wait.wait(timeout)?;
        let mut batch: Vec<Msg> = self.rx.try_iter().collect();
        self.wait.read_terminal(&mut batch)?;
        Ok(batch)
    }

    /// Blocks until a message is queued or `timeout` passes (forever when `None`), then returns everything queued.
    #[cfg(not(unix))]
    pub(in crate::app) fn wait(&mut self, timeout: Option<Duration>) -> io::Result<Vec<Msg>> {
        let closed = || io::Error::other("the UI channel closed");
        let first = match timeout {
            Some(t) => match self.rx.recv_timeout(t) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Err(closed()),
            },
            None => Some(self.rx.recv().map_err(|_| closed())?),
        };
        let mut batch = Vec::new();
        for msg in first.into_iter().chain(self.rx.try_iter()) {
            match msg {
                Msg::Input(e) => return Err(e),
                msg => batch.push(msg),
            }
        }
        Ok(batch)
    }
}

/// Reads terminal events until the terminal fails or the UI thread is gone. It polls with a short timeout so that a
/// [`Gate::Park`] is seen within [`POLL`]; while parked it reads nothing and only waits for [`Gate::Resume`]. It is
/// left behind when the UI returns (the process ends right after).
#[cfg(not(unix))]
fn read_input(out: &Outbox, gate: &Receiver<Gate>, parked: &Sender<()>) {
    loop {
        match gate.try_recv() {
            Ok(Gate::Park) => {
                parked.send(()).ok();
                if !wait_for_resume(gate, parked) {
                    return;
                }
            }
            Ok(Gate::Resume) | Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return,
        }
        match event::poll(POLL) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(e) => {
                out.send(Msg::Input(e));
                return;
            }
        }
        let burst = match read_burst() {
            Ok(burst) => burst,
            Err(e) => {
                out.send(Msg::Input(e));
                return;
            }
        };
        let msgs = burst_msgs(&burst);
        super::trace::line(|| format!("burst of {} events is {} messages", burst.len(), msgs.len()));
        for msg in msgs {
            if !out.send(msg) {
                return;
            }
        }
    }
}

/// Reads one burst of terminal events: the event that woke the thread and every event that follows within
/// [`BURST_GAP`] (within [`PASTE_GAP`] after an Enter). Inside a bracketed paste the burst waits for the end marker, up to
/// [`PASTE_STALL`] between events. A pasted block arrives in one burst, and a typed key is a burst of its own, so a key
/// costs a few milliseconds at most.
#[cfg(not(unix))]
fn read_burst() -> io::Result<Vec<event::Event>> {
    let first = event::read()?;
    super::trace::line(|| format!("raw {first:?}"));
    let mut burst = vec![first];
    let mut in_paste = super::burst::paste_open_after(false, &burst);
    loop {
        let wait = if in_paste {
            PASTE_STALL
        } else if burst.last().is_some_and(is_enter) {
            PASTE_GAP
        } else {
            BURST_GAP
        };
        if !event::poll(wait)? {
            return Ok(burst);
        }
        let next = event::read()?;
        super::trace::line(|| format!("raw {next:?}"));
        burst.push(next);
        in_paste = super::burst::paste_open_after(in_paste, &burst);
    }
}

#[cfg(not(unix))]
fn is_enter(ev: &event::Event) -> bool {
    matches!(ev, event::Event::Key(key) if key.code == event::KeyCode::Enter)
}

/// The messages of a burst: a paste is one `Event::Paste` (see `burst::events`), after the window's focus and resize
/// events of the burst; anything else goes on as the events it is, in order.
#[cfg(not(unix))]
fn burst_msgs(burst: &[event::Event]) -> Vec<Msg> {
    super::burst::events(burst).into_iter().map(Msg::Term).collect()
}

/// Blocks while parked; false when the UI is gone and the thread should end. Every [`Gate::Park`] is answered: a park
/// that comes while parked (a restart check repeats it every second) returns at once.
#[cfg(not(unix))]
fn wait_for_resume(gate: &Receiver<Gate>, parked: &Sender<()>) -> bool {
    loop {
        match gate.recv() {
            Ok(Gate::Resume) => return true,
            Ok(Gate::Park) => {
                parked.send(()).ok();
            }
            Err(_) => return false,
        }
    }
}

/// Appends the terminal events that are ready. Never blocks: crossterm's `poll(ZERO)` reports an event only once it
/// is parsed, so the `read` after it returns at once.
#[cfg(unix)]
fn read_terminal_events(batch: &mut Vec<Msg>) -> io::Result<()> {
    while event::poll(Duration::ZERO)? {
        let event = event::read()?;
        super::trace::line(|| format!("raw {event:?}"));
        batch.push(Msg::Term(event));
    }
    Ok(())
}

#[cfg(unix)]
mod unix {
    use std::fs::File;
    use std::io::{self, IsTerminal, Read};
    use std::os::fd::AsRawFd;
    use std::os::unix::io::RawFd;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::time::Duration;

    use mio::{Events, Interest, Token, Waker, unix::SourceFd};
    use signal_hook::SigId;

    use super::{Msg, read_terminal_events};

    const TTY: Token = Token(0);
    const SIGNAL: Token = Token(1);
    const WAKE: Token = Token(2);

    /// One poll over the terminal input, SIGWINCH and the waker. Edge-triggered: [`Wait::wait`] consumes the
    /// readiness, so the caller drains what is ready (the channel, then the terminal) before it waits again.
    pub(super) struct Wait {
        poll: mio::Poll,
        events: Events,
        /// Read end of SIGWINCH's self-pipe; the signal handler writes the write end.
        sigwinch: UnixStream,
        sigwinch_id: SigId,
        /// `None` in tests, which have no terminal to poll.
        tty: Option<TtyInput>,
        /// Keeps the waker's fd open while the poll waits on it: closing it drops a wake that is already pending.
        _wake: Arc<Waker>,
        /// Set while the terminal keys are not read (see [`super::InputGate::park`]).
        paused: Arc<std::sync::atomic::AtomicBool>,
    }

    /// The terminal input fd: stdin when it is a terminal, else `/dev/tty` (crossterm reads the same one). Kept open
    /// for as long as the poll is.
    struct TtyInput {
        fd: RawFd,
        _file: Option<File>,
    }

    impl Wait {
        /// The poll and its waker. `tty` decides whether the terminal input is polled; while `paused` is set the
        /// terminal is not read.
        pub(super) fn new(tty: bool, paused: Arc<std::sync::atomic::AtomicBool>) -> io::Result<(Self, Arc<Waker>)> {
            let poll = mio::Poll::new()?;
            let registry = poll.registry();
            let wake = Arc::new(Waker::new(registry, WAKE)?);
            let (sigwinch, writer) = UnixStream::pair()?;
            sigwinch.set_nonblocking(true)?;
            registry.register(&mut SourceFd(&sigwinch.as_raw_fd()), SIGNAL, Interest::READABLE)?;
            let sigwinch_id = signal_hook::low_level::pipe::register(signal_hook::consts::SIGWINCH, writer)?;
            let tty = if tty { Some(TtyInput::open()?) } else { None };
            if let Some(input) = &tty {
                registry.register(&mut SourceFd(&input.fd), TTY, Interest::READABLE)?;
            }
            let this = Self {
                poll,
                events: Events::with_capacity(4),
                sigwinch,
                sigwinch_id,
                tty,
                _wake: Arc::clone(&wake),
                paused,
            };
            Ok((this, wake))
        }

        /// Sleeps until the terminal input, SIGWINCH or the waker is ready, or `timeout` passes.
        pub(super) fn wait(&mut self, timeout: Option<Duration>) -> io::Result<()> {
            match self.poll.poll(&mut self.events, timeout) {
                Ok(()) => {}
                // The caller recomputes its deadlines after any return, so an interrupted wait just returns early.
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
            if self.events.iter().any(|e| e.token() == SIGNAL) {
                self.drain_sigwinch()?;
            }
            Ok(())
        }

        /// Empties SIGWINCH's self-pipe. crossterm reports the resize itself, from its own signal pipe, in
        /// [`Wait::read_terminal`].
        fn drain_sigwinch(&mut self) -> io::Result<()> {
            drain(&mut self.sigwinch)
        }

        /// Appends the terminal events that are ready, if there is a terminal.
        pub(super) fn read_terminal(&mut self, batch: &mut Vec<Msg>) -> io::Result<()> {
            if self.tty.is_some() && !self.paused.load(std::sync::atomic::Ordering::SeqCst) {
                read_terminal_events(batch)?;
            }
            Ok(())
        }
    }

    /// Reads until the pipe is empty (it is non-blocking).
    fn drain(pipe: &mut UnixStream) -> io::Result<()> {
        let mut buf = [0u8; 64];
        loop {
            let read = pipe.read(&mut buf);
            if matches!(read, Ok(n) if n > 0) {
                continue;
            }
            return match read {
                Err(e) if !matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => Err(e),
                _ => Ok(()),
            };
        }
    }

    impl Drop for Wait {
        fn drop(&mut self) {
            signal_hook::low_level::unregister(self.sigwinch_id);
        }
    }

    impl TtyInput {
        fn open() -> io::Result<Self> {
            if io::stdin().is_terminal() {
                return Ok(Self {
                    fd: io::stdin().as_raw_fd(),
                    _file: None,
                });
            }
            let file = File::options().read(true).write(true).open("/dev/tty")?;
            Ok(Self {
                fd: file.as_raw_fd(),
                _file: Some(file),
            })
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;

    /// The wait returns at once when the message is queued before it.
    #[test]
    fn send_then_wait_returns_the_message() {
        let (out, mut inbox) = build(false).unwrap();
        assert!(out.send(Msg::UiDone));
        let batch = inbox.wait(Some(Duration::from_secs(5))).unwrap();
        assert!(matches!(batch.as_slice(), [Msg::UiDone]));
    }

    /// A message sent from another thread wakes a wait that has no other reason to return. The sender drops its
    /// [`Outbox`] right after sending, which is the case that lost the wake before the poll kept the waker alive.
    #[test]
    fn message_from_another_thread_wakes_the_wait() {
        for round in 0..50 {
            let (out, mut inbox) = build(false).unwrap();
            let delay = Duration::from_millis(round % 5);
            let sender = thread::spawn(move || {
                thread::sleep(delay);
                out.send(Msg::AgentDone)
            });
            let started = Instant::now();
            // A SIGWINCH from another test in this process (sigwinch_wakes_the_wait) wakes every live wait early, and
            // such a wait returns empty (see `Inbox::wait`): retry until the message or the deadline comes. The
            // deadline is far past any wake: it only catches a lost wake, and a sender thread can lose a second to load.
            let deadline = Duration::from_secs(5);
            let mut batch = Vec::new();
            while batch.is_empty() && started.elapsed() < deadline {
                batch = inbox.wait(Some(deadline.saturating_sub(started.elapsed()))).unwrap();
            }
            assert!(sender.join().unwrap());
            assert!(matches!(batch.as_slice(), [Msg::AgentDone]), "round {round}");
            assert!(started.elapsed() < deadline, "round {round}: the wait timed out");
        }
    }

    /// Messages come back in the order they were sent, from several threads' sends made before the wait.
    #[test]
    fn messages_keep_their_order() {
        let (out, mut inbox) = build(false).unwrap();
        let other = out.clone();
        assert!(out.send(Msg::AgentDone));
        assert!(thread::spawn(move || other.send(Msg::UiDone)).join().unwrap());
        assert!(out.send(Msg::AgentDone));
        let batch = inbox.wait(Some(Duration::from_secs(5))).unwrap();
        assert!(matches!(
            batch.as_slice(),
            [Msg::AgentDone, Msg::UiDone, Msg::AgentDone]
        ));
    }

    /// A resize (SIGWINCH) wakes the wait at once; the resize event itself comes from crossterm.
    #[test]
    fn sigwinch_wakes_the_wait() {
        let (_out, mut inbox) = build(false).unwrap();
        let status = std::process::Command::new("kill")
            .args(["-WINCH", &std::process::id().to_string()])
            .status()
            .unwrap();
        assert!(status.success());
        let started = Instant::now();
        inbox.wait(Some(Duration::from_secs(5))).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "SIGWINCH did not wake the wait"
        );
    }

    /// Without a message the wait returns empty when its timeout passes.
    #[test]
    fn wait_times_out_empty() {
        let (_out, mut inbox) = build(false).unwrap();
        let batch = inbox.wait(Some(Duration::from_millis(10))).unwrap();
        assert!(batch.is_empty());
    }
}
