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
#[cfg(any(not(unix), test))]
use std::time::Instant;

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

/// The channel of a test: there is no terminal to poll.
#[cfg(all(test, unix))]
pub(in crate::app) fn quiet_pair() -> io::Result<(Outbox, Inbox)> {
    build(false)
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
/// stops at the first record it drops (a modifier key on its own is one: it is no event), so the poll waits a few
/// milliseconds to see the rest of a paste.
#[cfg(any(not(unix), test))]
const BURST_GAP: Duration = Duration::from_millis(5);
/// How long the input thread waits for the next event while a bracketed paste is open (its end marker has not come): a
/// terminal sends a paste in pieces, and a piece can come a while after the last. Past this the paste is taken as it is.
#[cfg(any(not(unix), test))]
const PASTE_STALL: Duration = Duration::from_millis(500);
/// How many records of one burst are traced, one line each (see [`trace_record`]). A flood's records beyond them are counted in
/// the burst's line only: each trace line is a file append on the work PC, and one per record of a 64 KB paste took the
/// reader 110 s.
#[cfg(any(not(unix), test))]
const TRACED_RECORDS: usize = 64;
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
    let mut joiner = super::burst::Joiner::default();
    let mut full = false;
    loop {
        // After a full burst crossterm may hold records it has taken from the console: they are read before a park, or the
        // engine that starts next would never see them.
        let order = if full {
            Err(TryRecvError::Empty)
        } else {
            gate.try_recv()
        };
        match order {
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
            Ok(false) => {
                full = false;
                continue;
            }
            Err(e) => {
                out.send(Msg::Input(e));
                return;
            }
        }
        let burst = match read_burst(&mut Terminal, joiner.may_continue(Instant::now())) {
            Ok(read) => read,
            Err(e) => {
                out.send(Msg::Input(e));
                return;
            }
        };
        full = burst.full;
        let read = burst.events.len();
        let events = joiner.join(burst.events, burst.started, Instant::now);
        super::trace::line(|| format!("burst of {read} events is {} messages", events.len()));
        for msg in events.into_iter().map(Msg::Term) {
            if !out.send(msg) {
                return;
            }
        }
    }
}

/// Where the reader takes its terminal events from: crossterm's ([`Terminal`]), or a script in the tests.
#[cfg(any(not(unix), test))]
trait Records {
    /// Whether an event is ready within `wait`, as crossterm's `poll` reports it.
    fn poll(&mut self, wait: Duration) -> io::Result<bool>;
    /// The next event, waiting for it when none is ready.
    fn read(&mut self) -> io::Result<event::Event>;
    /// The time the waits are measured with.
    fn now(&self) -> Instant;
}

/// One read of the terminal (see [`read_burst`]).
#[cfg(any(not(unix), test))]
struct Burst {
    /// When its first event was read.
    started: Instant,
    events: Vec<event::Event>,
    /// Whether it ended because it was full, not because nothing more was ready.
    full: bool,
}

/// The terminal's events, from crossterm.
#[cfg(not(unix))]
struct Terminal;

#[cfg(not(unix))]
impl Records for Terminal {
    fn poll(&mut self, wait: Duration) -> io::Result<bool> {
        event::poll(wait)
    }

    fn read(&mut self) -> io::Result<event::Event> {
        event::read()
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Reads one burst of terminal events: the event that woke the thread and every event that follows within
/// [`BURST_GAP`]. Inside a bracketed paste the burst waits for the end marker, up to [`PASTE_STALL`] between events, and ends
/// when the paste has been open for [`PASTE_MAX_OPEN`] or is [`PASTE_MAX_EVENTS`] long (see `burst::open_paste_is_full`). A
/// pasted block arrives in one burst, and a typed key is a burst of its own, so a key costs a few milliseconds at most. An Enter does
/// not hold the burst open: the keys after it are a burst of their own, and whether the Enter submits is judged by the burst's
/// content (see `burst::Joiner`). Only soon after a paste (`after_paste`) a CR waits for its LF (`burst::LATE_LF_FOR`), and a
/// read that holds much text already waits longer for the rest of it (`burst::patience`).
#[cfg(any(not(unix), test))]
fn read_burst(records: &mut impl Records, after_paste: bool) -> io::Result<Burst> {
    let first = records.read()?;
    let started = records.now();
    let mut burst = vec![first];
    trace_record(&burst);
    let mut paste_since = super::burst::paste_open_after(false, &burst).then_some(started);
    let mut keys = usize::from(super::burst::ends_in_press(&burst));
    let mut waited = Duration::ZERO;
    loop {
        let asked = records.now();
        let wait = match paste_since {
            Some(since) => {
                let open_for = asked.duration_since(since);
                if super::burst::open_paste_is_full(open_for, burst.len()) {
                    return Ok(Burst {
                        started,
                        events: burst,
                        full: true,
                    });
                }
                PASTE_STALL.min(super::burst::PASTE_MAX_OPEN.saturating_sub(open_for))
            }
            None if after_paste && super::burst::ends_in_cr(&burst) => super::burst::LATE_LF_FOR,
            None => BURST_GAP + super::burst::patience(keys, waited),
        };
        if !records.poll(wait)? {
            return Ok(Burst {
                started,
                events: burst,
                full: false,
            });
        }
        waited += records.now().duration_since(asked);
        let next = records.read()?;
        burst.push(next);
        trace_record(&burst);
        keys += usize::from(super::burst::ends_in_press(&burst));
        let open = super::burst::paste_open_after(paste_since.is_some(), &burst);
        paste_since = open.then(|| paste_since.unwrap_or_else(|| records.now()));
    }
}

/// Traces the record the burst holds last, for the first [`TRACED_RECORDS`] records of a burst.
#[cfg(any(not(unix), test))]
fn trace_record(burst: &[event::Event]) {
    if burst.len() > TRACED_RECORDS {
        return;
    }
    if let Some(record) = burst.last() {
        super::trace::line(|| format!("raw {record:?}"));
    }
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
        let timeout = Duration::from_millis(50);
        let started = Instant::now();
        let batch = inbox.wait(Some(timeout)).unwrap();
        assert!(batch.is_empty());
        let waited = started.elapsed();
        assert!(waited >= timeout, "returned after {waited:?}");
    }
}

#[cfg(test)]
mod read_burst_tests {
    use std::collections::VecDeque;
    use std::time::Instant;

    use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

    use super::*;
    use crate::app::run::burst;

    /// The terminal's events as a script: each event with the time that passes before it. `clock` is the script's time: a poll
    /// passes it, nothing sleeps.
    struct Script {
        events: VecDeque<(Duration, Event)>,
        start: Instant,
        clock: Duration,
    }

    impl Script {
        fn new(events: VecDeque<(Duration, Event)>) -> Self {
            Self {
                events,
                start: Instant::now(),
                clock: Duration::ZERO,
            }
        }
    }

    impl Records for Script {
        fn poll(&mut self, wait: Duration) -> io::Result<bool> {
            let Some((gap, _)) = self.events.front_mut() else {
                self.clock += wait;
                return Ok(false);
            };
            let passed = wait.min(*gap);
            *gap -= passed;
            self.clock += passed;
            Ok(gap.is_zero())
        }

        fn read(&mut self) -> io::Result<Event> {
            let (gap, event) = self
                .events
                .pop_front()
                .ok_or_else(|| io::Error::other("the script is over"))?;
            self.clock += gap;
            Ok(event)
        }

        fn now(&self) -> Instant {
            self.start + self.clock
        }
    }

    /// The key presses and releases of `text` as `ConPTY` sends them: a character is a press and a release, a CR is an
    /// Enter key, a line feed an Enter key with Control set. `gap` is the time before the first record of `text`; the others follow at once.
    fn conpty_records(text: &str, gap: Duration) -> VecDeque<(Duration, Event)> {
        let mut records = VecDeque::new();
        for (i, c) in text.chars().enumerate() {
            let (code, modifiers) = match c {
                '\r' => (KeyCode::Enter, KeyModifiers::NONE),
                '\n' => (KeyCode::Enter, KeyModifiers::CONTROL),
                '\u{1b}' => (KeyCode::Esc, KeyModifiers::NONE),
                c => (KeyCode::Char(c), KeyModifiers::NONE),
            };
            let press_gap = if i == 0 { gap } else { Duration::ZERO };
            records.push_back((press_gap, key(code, modifiers, KeyEventKind::Press)));
            records.push_back((Duration::ZERO, key(code, modifiers, KeyEventKind::Release)));
        }
        records
    }

    fn key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Event {
        Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))
    }

    /// The reads of a script, until it is over: each burst's events.
    fn reads(mut script: Script) -> Vec<Vec<Event>> {
        let mut bursts = Vec::new();
        while !script.events.is_empty() {
            bursts.push(read_burst(&mut script, false).unwrap().events);
        }
        bursts
    }

    /// Keys typed a few characters apart with a gap before their line end are two reads: the typed prompt is not held.
    #[test]
    fn typed_keys_before_a_line_end_after_a_gap_are_their_own_read() {
        let mut records = conpty_records("abc", Duration::ZERO);
        records.extend(conpty_records("\n", Duration::from_millis(300)));
        let bursts = reads(Script::new(records));
        assert_eq!(bursts.len(), 2, "the keys, then the Enter");
        let enter: Vec<Event> = conpty_records("\n", Duration::ZERO)
            .into_iter()
            .map(|(_, event)| event)
            .collect();
        assert_eq!(bursts[1], enter, "the Enter is keys, and submits");
    }

    /// A 64 KB unbracketed paste split into four pieces by pauses (no line end anywhere) is four pastes: none of them has an Enter key,
    /// so nothing is sent.
    #[test]
    fn a_split_unbracketed_flood_sends_nothing_before_its_line_end() {
        let piece = "x".repeat(16 * 1024);
        let mut records = VecDeque::new();
        for _ in 0..4 {
            records.extend(conpty_records(&piece, Duration::from_millis(300)));
        }
        let bursts = reads(Script::new(records));
        assert_eq!(bursts.len(), 4, "each piece is its own read");
        for burst in &bursts {
            assert_eq!(burst::events(burst, false), [Event::Paste(piece.clone())]);
        }
    }

    /// The limit of a split unbracketed paste: when its line end is the first key of a read of its own, that Enter is a typed
    /// Enter and submits the text before it (the rule keeps a line end in the read it came in). A bracketed paste is not split
    /// this way; see `a_64_kb_paste_is_one_editor_buffer` in `windows_conpty.rs`.
    #[test]
    fn a_line_end_in_its_own_read_after_a_split_flood_is_an_enter_key() {
        let mut records = conpty_records(&"x".repeat(64 * 1024 - 9), Duration::ZERO);
        records.extend(conpty_records("\nline two", Duration::from_millis(300)));
        let bursts = reads(Script::new(records));
        assert_eq!(bursts.len(), 2, "the text, then the line end");
        let events = burst::events(&bursts[1], false);
        assert!(
            matches!(events.first(), Some(Event::Key(key)) if key.code == KeyCode::Enter && key.kind == KeyEventKind::Press),
            "the line end is an Enter key: {:?}",
            events.first()
        );
    }

    /// What one event adds to the editor, as the app applies it: a paste and a character are text, an Enter with Control is a
    /// newline, and a plain Enter submits (`<submit>`). A release adds nothing.
    fn in_the_editor(event: Event) -> String {
        let key = match event {
            Event::Paste(paste) => return paste,
            Event::Key(key) if key.kind == KeyEventKind::Press => key,
            _ => return String::new(),
        };
        match key.code {
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter if key.modifiers == KeyModifiers::CONTROL => "\n".into(),
            KeyCode::Enter => "<submit>".into(),
            code => format!("<{code:?}>"),
        }
    }

    /// What the editor holds after the script's reads went through the reader and its [`burst::Joiner`].
    fn typed_into_the_editor(records: VecDeque<(Duration, Event)>) -> String {
        let mut script = Script::new(records);
        let mut joiner = burst::Joiner::default();
        let mut text = String::new();
        while let Some((gap, _)) = script.events.front_mut() {
            script.clock += std::mem::take(gap);
            let after_paste = joiner.may_continue(script.now());
            let read = read_burst(&mut script, after_paste).unwrap();
            let events = joiner.join(read.events, read.started, || script.now());
            text.extend(events.into_iter().map(in_the_editor));
        }
        text
    }

    /// The time between the two halves of a cut paste: none, a pipe's, the 123 ms of GitHub's run 51625163989, and a machine that
    /// stood still for most of a second.
    const CUT_GAPS: [u64; 4] = [0, 30, 123, 900];

    /// `paste` cut once at every record (a key's press or its release), the rest `gap` later, for each of `gaps`: the cuts whose
    /// text is not `expected`. `cuts` is the range of characters the cuts fall in.
    fn wrong_cuts(paste: &str, cuts: std::ops::Range<usize>, gaps: &[u64], expected: &str) -> Vec<String> {
        let cut_at = |gap: u64, cut: usize| {
            let mut records = conpty_records(paste, Duration::ZERO);
            records[cut].0 = Duration::from_millis(gap);
            let text = typed_into_the_editor(records);
            (text != expected).then(|| format!("{paste:?} cut after record {cut}, {gap} ms: {text:?}"))
        };
        let records = cuts.start * 2 + 1..cuts.end * 2;
        gaps.iter()
            .flat_map(|&gap| records.clone().filter_map(move |cut| cut_at(gap, cut)))
            .collect()
    }

    /// A paste with CRLF line ends cut after every record, with and without a gap, plain and between its markers: each CRLF is one
    /// line break, two in a row are two, and nothing is submitted.
    #[test]
    fn a_crlf_paste_cut_anywhere_keeps_one_line_break_per_line_end() {
        let mut wrong = Vec::new();
        for paste in ["line one\r\nline two\r\nline three", "line one\r\n\r\nline two"] {
            let expected = paste.replace("\r\n", "\n");
            wrong.extend(wrong_cuts(paste, 0..paste.len(), &CUT_GAPS, &expected));
            let marked = format!("\x1b[200~{paste}\x1b[201~");
            wrong.extend(wrong_cuts(&marked, 6..6 + paste.len(), &CUT_GAPS, &expected));
            // Inside the end marker too, as long as the reader holds an open paste (`PASTE_STALL`).
            wrong.extend(wrong_cuts(
                &marked,
                6 + paste.len()..marked.len(),
                &CUT_GAPS[..3],
                &expected,
            ));
        }
        assert!(wrong.is_empty(), "{} wrong cuts:\n{}", wrong.len(), wrong.join("\n"));
    }

    /// A paste in three pieces, the second cut between the two halves of a CRLF, after so few characters that they look typed: the
    /// line end is the paste's, wherever the first cut is.
    #[test]
    fn a_crlf_paste_cut_twice_keeps_one_line_break_per_line_end() {
        let paste = "line one\r\nline two\r\nline three";
        let expected = paste.replace("\r\n", "\n");
        let last_cr = paste.rfind('\r').unwrap() * 2;
        let cut_at = |first: usize, second: usize, late: u64| {
            let mut records = conpty_records(paste, Duration::ZERO);
            records[first].0 = Duration::from_millis(150);
            records[second].0 = Duration::from_millis(late);
            let text = typed_into_the_editor(records);
            (text != expected).then(|| format!("cut before records {first} and {second}, {late} ms: {text:?}"))
        };
        let cut_at = &cut_at;
        // The first line end is in the first piece, which makes it a paste. The second cut is before the release of the CR, or before
        // the LF.
        let wrong: Vec<String> = ("line one\r".len() * 2..=last_cr)
            .flat_map(|first| [last_cr + 1, last_cr + 2].map(|second| (first, second)))
            .flat_map(|(first, second)| [30, 51, 123].map(|late| cut_at(first, second, late)))
            .flatten()
            .collect();
        assert!(wrong.is_empty(), "{} wrong cuts:\n{}", wrong.len(), wrong.join("\n"));
    }

    /// An Enter typed after a paste submits, soon or late, with or without typed text before it.
    #[test]
    fn an_enter_typed_after_a_paste_submits() {
        for (typed, after) in [("\r", 300), ("\r", 1500), ("\r", 3000), ("ok\r", 300)] {
            let mut records = conpty_records("line one\r\nline two", Duration::ZERO);
            for key in typed.chars() {
                records.extend(conpty_records(&key.to_string(), Duration::from_millis(after)));
            }
            let expected = format!("line one\nline two{}", typed.replace('\r', "<submit>"));
            assert_eq!(typed_into_the_editor(records), expected, "{after} ms after");
        }
    }

    /// The same for a paste that ends in its CRLF. One cut is like typing and stays so: the whole text in one read with no line end
    /// in it, then the CRLF alone. Nothing tells the first piece from typed keys.
    #[test]
    fn a_paste_with_a_trailing_crlf_cut_anywhere_is_not_submitted() {
        let two = "line one\r\nline two\r\n";
        let wrong = wrong_cuts(two, 0..two.len(), &CUT_GAPS, "line one\nline two\n");
        assert!(wrong.is_empty(), "{} wrong cuts:\n{}", wrong.len(), wrong.join("\n"));
        let one = "single line\r\n";
        let mut wrong = wrong_cuts(one, 0..11, &CUT_GAPS, "single line\n");
        // The last cut of that range is between the text and its CRLF.
        wrong.retain(|cut| !cut.contains("cut after record 21,") && !cut.contains("cut after record 22,"));
        wrong.extend(wrong_cuts(one, 12..one.len(), &CUT_GAPS, "single line\n"));
        assert!(wrong.is_empty(), "{} wrong cuts:\n{}", wrong.len(), wrong.join("\n"));
    }

    /// The same with LF line ends (a gap of any length) and with CR line ends (a gap within the paste window: a CR that comes later is
    /// the same key as a typed Enter).
    #[test]
    fn an_lf_or_a_cr_paste_cut_anywhere_keeps_one_line_break_per_line_end() {
        let expected = "line one\nline two\n\nline three";
        let mut wrong = wrong_cuts(expected, 0..expected.len(), &CUT_GAPS, expected);
        let cr = expected.replace('\n', "\r");
        wrong.extend(wrong_cuts(&cr, 0..cr.len(), &CUT_GAPS[..2], expected));
        assert!(wrong.is_empty(), "{} wrong cuts:\n{}", wrong.len(), wrong.join("\n"));
    }

    /// A long paste is one read when its sender stalls in it, wherever that is: the reader is faster than what sends the paste, and
    /// two reads would be two pastes in the prompt.
    #[test]
    fn a_long_paste_whose_sender_stalls_is_one_read() {
        let paste = format!("{}\r\n", "y".repeat(78)).repeat(100);
        for cut in [1000, 4097, 8159, 9999] {
            let mut records = conpty_records(&paste, Duration::ZERO);
            for later in 0..5 {
                records[cut + later * 1000].0 = Duration::from_millis(60);
            }
            assert_eq!(reads(Script::new(records)).len(), 1, "stalls from record {cut} on");
        }
    }

    /// The wait goes by the keys pressed: 40 characters are waited for 15 ms, so a program that sends a prompt and 20 ms later its
    /// Enter sends the prompt.
    #[test]
    fn an_enter_sent_shortly_after_a_text_is_its_own_read() {
        let reads_with = |gap| {
            let mut records = conpty_records(&"y".repeat(40), Duration::ZERO);
            records.extend(conpty_records("\r", Duration::from_millis(gap)));
            reads(Script::new(records)).len()
        };
        assert_eq!((reads_with(14), reads_with(20)), (1, 2));
    }

    /// The longer wait of a long read is no endless one: a key held down after it, one press every 33 ms, is applied within a second
    /// or so and not only when it is let go. What is typed is not waited for at all.
    #[test]
    fn a_key_held_after_a_long_paste_is_not_held_back() {
        let mut records = conpty_records(&"y".repeat(10_000), Duration::ZERO);
        for _ in 0..300 {
            records.extend(conpty_records("x", Duration::from_millis(33)));
        }
        let mut script = Script::new(records);
        read_burst(&mut script, false).unwrap();
        assert!(
            script.clock < Duration::from_millis(1200),
            "read for {:?}",
            script.clock
        );
        let next = script.clock;
        read_burst(&mut script, false).unwrap();
        assert!(script.clock < next + Duration::from_millis(50), "the next key alone");
    }

    /// A paste that stays open too long ends as a full read: the reader then goes on reading before it lets go of the terminal.
    #[test]
    fn an_open_paste_that_does_not_end_is_a_full_read() {
        let mut records = conpty_records("\x1b[200~", Duration::ZERO);
        for _ in 0..40 {
            records.extend(conpty_records("x", Duration::from_millis(400)));
        }
        let mut script = Script::new(records);
        let read = read_burst(&mut script, false).unwrap();
        assert!(read.full && !script.events.is_empty());
        let typed = read_burst(&mut Script::new(conpty_records("x", Duration::ZERO)), false).unwrap();
        assert!(!typed.full, "nothing more was ready");
    }

    /// Keys typed 40 ms apart are one read each.
    #[test]
    fn keys_typed_40_ms_apart_are_one_read_each() {
        let mut records = VecDeque::new();
        for c in "typed".chars() {
            records.extend(conpty_records(&c.to_string(), Duration::from_millis(40)));
        }
        assert_eq!(reads(Script::new(records)).len(), 5);
    }

    /// Timing: the 131,072 records of a 64 KB paste, read with no trace. Run with `cargo test -p spidair-tui --lib --release --
    /// --ignored --nocapture a_64_kb_flood_is_read_in_milliseconds`.
    #[test]
    #[ignore = "timing; run with --release"]
    fn a_64_kb_flood_is_read_in_milliseconds() {
        let payload = format!("{}\nline two", "x".repeat(64 * 1024 - 9));
        let records = conpty_records(&payload, Duration::ZERO);
        let count = records.len();
        let started = Instant::now();
        let bursts = reads(Script::new(records));
        println!(
            "read {count} records in {} us as {} read(s)",
            started.elapsed().as_micros(),
            bursts.len()
        );
        assert_eq!(bursts.len(), 1);
    }
}
