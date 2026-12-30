use std::{collections::VecDeque, io, time::Duration};

use mio::{unix::SourceFd, Events, Interest, Poll, Token};
use signal_hook_mio::v1_0::Signals;

#[cfg(feature = "event-stream")]
use crate::event::sys::Waker;
use crate::event::{
    source::EventSource, sys::unix::parse::{alt_underscore, parse_event}, timeout::PollTimeout, Event, InternalEvent, KeyCode,
};
use crate::terminal::sys::file_descriptor::{tty_fd, FileDesc};
use rustix::event::{poll, PollFd, PollFlags, Timespec};

// Tokens to identify file descriptor
const TTY_TOKEN: Token = Token(0);
const SIGNAL_TOKEN: Token = Token(1);
#[cfg(feature = "event-stream")]
const WAKE_TOKEN: Token = Token(2);

// I (@zrzka) wasn't able to read more than 1_022 bytes when testing
// reading on macOS/Linux -> we don't need bigger buffer and 1k of bytes
// is enough.
const TTY_BUFFER_SIZE: usize = 1_024;

pub(crate) struct UnixInternalEventSource {
    poll: Poll,
    events: Events,
    parser: Parser,
    tty_buffer: [u8; TTY_BUFFER_SIZE],
    tty_fd: FileDesc<'static>,
    signals: Signals,
    #[cfg(feature = "event-stream")]
    waker: Waker,
}

impl UnixInternalEventSource {
    pub fn new() -> io::Result<Self> {
        UnixInternalEventSource::from_file_descriptor(tty_fd()?)
    }

    pub(crate) fn from_file_descriptor(input_fd: FileDesc<'static>) -> io::Result<Self> {
        let poll = Poll::new()?;
        let registry = poll.registry();

        let tty_raw_fd = input_fd.raw_fd();
        let mut tty_ev = SourceFd(&tty_raw_fd);
        registry.register(&mut tty_ev, TTY_TOKEN, Interest::READABLE)?;

        let mut signals = Signals::new([signal_hook::consts::SIGWINCH])?;
        registry.register(&mut signals, SIGNAL_TOKEN, Interest::READABLE)?;

        #[cfg(feature = "event-stream")]
        let waker = Waker::new(registry, WAKE_TOKEN)?;

        Ok(UnixInternalEventSource {
            poll,
            events: Events::with_capacity(3),
            parser: Parser::default(),
            tty_buffer: [0u8; TTY_BUFFER_SIZE],
            tty_fd: input_fd,
            signals,
            #[cfg(feature = "event-stream")]
            waker,
        })
    }
}

impl EventSource for UnixInternalEventSource {
    fn try_read(&mut self, timeout: Option<Duration>) -> io::Result<Option<InternalEvent>> {
        if let Some(event) = self.parser.next() {
            return Ok(Some(event));
        }
        // Checked directly, not only on the edge: an edge consumed by an earlier poll (a batch that also had a resize)
        // would leave the input unread until the next key press.
        read_tty(&self.tty_fd, &mut self.tty_buffer, &mut self.parser);
        if let Some(event) = self.parser.next() {
            return Ok(Some(event));
        }

        let timeout = PollTimeout::new(timeout);

        loop {
            if let Err(e) = self.poll.poll(&mut self.events, timeout.leftover()) {
                // Mio will throw an interrupted error in case of cursor position retrieval. We need to retry until it succeeds.
                // Previous versions of Mio (< 0.7) would automatically retry the poll call if it was interrupted (if EINTR was returned).
                // https://docs.rs/mio/0.7.0/mio/struct.Poll.html#notes
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                } else {
                    return Err(e);
                }
            };

            if self.events.is_empty() {
                // No readiness events = timeout
                return Ok(None);
            }

            for token in self.events.iter().map(|x| x.token()) {
                match token {
                    TTY_TOKEN => read_tty(&self.tty_fd, &mut self.tty_buffer, &mut self.parser),
                    SIGNAL_TOKEN => {
                        if self.signals.pending().next() == Some(signal_hook::consts::SIGWINCH) {
                            // TODO Should we remove tput?
                            //
                            // This can take a really long time, because terminal::size can
                            // launch new process (tput) and then it parses its output. It's
                            // not a really long time from the absolute time point of view, but
                            // it's a really long time from the mio, async-std/tokio executor, ...
                            // point of view.
                            // Queued, not returned: a token after this one in the same batch still has to be read
                            // (its edge is consumed by this poll).
                            let new_size = crate::terminal::size()?;
                            self.parser.internal_events.push_back(InternalEvent::Event(Event::Resize(
                                new_size.0, new_size.1,
                            )));
                        }
                    }
                    #[cfg(feature = "event-stream")]
                    WAKE_TOKEN => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::Interrupted,
                            "Poll operation was woken up by `Waker::wake`",
                        ));
                    }
                    _ => unreachable!("Synchronize Evented handle registration & token handling"),
                }
            }

            if let Some(event) = self.parser.next() {
                return Ok(Some(event));
            }

            // Processing above can take some time, check if timeout expired
            if timeout.elapsed() {
                return Ok(None);
            }
        }
    }

    #[cfg(feature = "event-stream")]
    fn waker(&self) -> Waker {
        self.waker.clone()
    }
}

/// How long a read that ends in an ESC byte waits for the rest of an escape sequence before the byte is the Esc key. A
/// network or a multiplexer can split a sequence there; what a terminal sends for one key comes far closer together.
const ESCAPE_WAIT: Timespec = Timespec { tv_sec: 0, tv_nsec: 50_000_000 };
/// No wait: only what the tty has now.
const NO_WAIT: Timespec = Timespec { tv_sec: 0, tv_nsec: 0 };

/// Parses all the input the tty has now. Input left unread would not wake a later poll: the edge is consumed here or by an
/// earlier poll. The tty is not non-blocking, so a read on an empty tty would wait: ask first. Input that ends in an ESC
/// byte is waited on for [`ESCAPE_WAIT`]: with nothing after it, it is the Esc key.
fn read_tty(fd: &FileDesc<'_>, buffer: &mut [u8], parser: &mut Parser) {
    let mut wait = NO_WAIT;
    while tty_has_input(fd, &wait) {
        match fd.read(buffer) {
            Ok(0) => break,
            Ok(read_count) => parser.advance(&buffer[..read_count]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
        wait = if parser.ends_in_escape() { ESCAPE_WAIT } else { NO_WAIT };
    }
    parser.finish_escape();
}

//
// Following `Parser` structure exists for two reasons:
//
//  * mimic anes Parser interface
//  * move the advancing, parsing, ... stuff out of the `try_read` method
//
#[derive(Debug)]
struct Parser {
    buffer: Vec<u8>,
    internal_events: VecDeque<InternalEvent>,
}

impl Default for Parser {
    fn default() -> Self {
        Parser {
            // This buffer is used for -> 1 <- ANSI escape sequence. Are we
            // aware of any ANSI escape sequence that is bigger? Can we make
            // it smaller?
            //
            // Probably not worth spending more time on this as "there's a plan"
            // to use the anes crate parser.
            buffer: Vec::with_capacity(256),
            // TTY_BUFFER_SIZE is 1_024 bytes. How many ANSI escape sequences can
            // fit? What is an average sequence length? Let's guess here
            // and say that the average ANSI escape sequence length is 8 bytes. Thus
            // the buffer size should be 1024/8=128 to avoid additional allocations
            // when processing large amounts of data.
            //
            // There's no need to make it bigger, because when you look at the `try_read`
            // method implementation, all events are consumed before the next TTY_BUFFER
            // is processed -> events pushed.
            internal_events: VecDeque::with_capacity(128),
        }
    }
}

impl Parser {
    /// Whether the input so far ends in an ESC byte that starts nothing yet (the Esc key, or a sequence cut there), or
    /// in `ESC _` (Alt+`_` or the start of an APC).
    fn ends_in_escape(&self) -> bool {
        self.buffer == b"\x1B" || self.buffer == b"\x1B_"
    }

    /// Nothing followed the ESC byte (or `ESC _`) the input ended in: it is the Esc key or Alt+`_`.
    fn finish_escape(&mut self) {
        if !self.ends_in_escape() {
            return;
        }
        if self.buffer == b"\x1B_" {
            self.internal_events.push_back(alt_underscore());
        } else {
            self.push_escape();
        }
        self.buffer.clear();
    }

    fn push_escape(&mut self) {
        self.internal_events
            .push_back(InternalEvent::Event(Event::Key(KeyCode::Esc.into())));
    }

    fn advance(&mut self, buffer: &[u8]) {
        for byte in buffer {
            self.buffer.push(*byte);
            // `ESC _` followed by anything but `G` is Alt+`_`: keep that byte for the next event.
            if self.buffer.len() == 3 && &self.buffer[..2] == b"\x1B_" && self.buffer[2] != b'G' {
                self.internal_events.push_back(alt_underscore());
                self.buffer.drain(..2);
            }

            // Two ESC bytes: the first is the Esc key, the second may start a sequence (or be the key again). parse_event
            // makes one key of the pair and drops the second byte.
            if self.buffer == b"\x1B\x1B" {
                self.push_escape();
                self.buffer.pop();
                continue;
            }

            // An ESC byte alone is never complete here: read_tty decides (see ends_in_escape).
            match parse_event(&self.buffer, true) {
                Ok(Some(ie)) => {
                    self.internal_events.push_back(ie);
                    self.buffer.clear();
                }
                Ok(None) => {
                    // Event can't be parsed, because we don't have enough bytes for
                    // the current sequence. Keep the buffer and process next bytes.
                }
                Err(_) => {
                    // Event can't be parsed (not enough parameters, parameter is not a number, ...).
                    // Clear the buffer and continue with another sequence.
                    self.buffer.clear();
                }
            }
        }
    }
}

impl Iterator for Parser {
    type Item = InternalEvent;

    fn next(&mut self) -> Option<Self::Item> {
        self.internal_events.pop_front()
    }
}

/// Whether the tty has input (or a hangup) to read within `wait`.
fn tty_has_input(fd: &FileDesc<'_>, wait: &Timespec) -> bool {
    loop {
        let mut fds = [PollFd::new(fd, PollFlags::IN)];
        match poll(&mut fds, Some(wait)) {
            Ok(ready) => return ready > 0,
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return false,
        }
    }
}
