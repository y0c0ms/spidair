//! A private line to a browser: two pipes whose other ends only that browser gets. Unlike a debugging port, nobody else can reach it.

use std::io::{PipeReader, PipeWriter, Result, pipe};
use std::os::windows::io::AsRawHandle as _;

use super::win;

/// The line before the browser runs. See the [module docs](self).
#[derive(Debug)]
pub struct Wire {
    ours: (PipeWriter, PipeReader),
    theirs: (PipeReader, PipeWriter),
}

impl Wire {
    /// Makes the pipes. A program that is started from now on until [`Self::connected`] gets the browser's ends.
    ///
    /// # Errors
    /// Windows gives no pipe.
    pub fn new() -> Result<Self> {
        let (their_reader, our_writer) = pipe()?;
        let (our_reader, their_writer) = pipe()?;
        win::hand_down(their_reader.as_raw_handle())?;
        win::hand_down(their_writer.as_raw_handle())?;
        Ok(Self {
            ours: (our_writer, our_reader),
            theirs: (their_reader, their_writer),
        })
    }

    /// The arguments that tell the browser its ends.
    #[must_use]
    pub fn args(&self) -> [String; 2] {
        let number = |handle: *mut std::ffi::c_void| handle.addr();
        let (reader, writer) = (
            number(self.theirs.0.as_raw_handle()),
            number(self.theirs.1.as_raw_handle()),
        );
        [
            "--remote-debugging-pipe".to_owned(),
            format!("--remote-debugging-io-pipes={reader},{writer}"),
        ]
    }

    /// The browser was started: its ends are closed here. The browser ends when ours are.
    #[must_use]
    pub fn connected(self) -> (PipeWriter, PipeReader) {
        self.ours
    }
}
