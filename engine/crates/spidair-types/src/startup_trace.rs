//! `SPIDAIR_STARTUP_TRACE=<file>`: one line per startup step (`<micros since the first mark> <step>`), appended to the
//! file: the steps of a resume before the first frame, and the first frame itself (`first_draw`). For finding where the
//! start of a big session goes. Off, and free, unless the variable is set.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static SINK: OnceLock<Option<Mutex<File>>> = OnceLock::new();
static START: OnceLock<Instant> = OnceLock::new();

fn sink() -> Option<&'static Mutex<File>> {
    SINK.get_or_init(|| {
        std::env::var_os("SPIDAIR_STARTUP_TRACE")
            .and_then(|path| OpenOptions::new().create(true).append(true).open(path).ok())
            .map(Mutex::new)
    })
    .as_ref()
}

/// Appends the line `step` with the time since the first mark, when the trace is on. The first mark is the process
/// start: it is called first thing in the binary.
pub fn mark(step: &str) {
    let Some(file) = sink() else { return };
    let start = START.get_or_init(Instant::now);
    if let Ok(mut file) = file.lock() {
        writeln!(file, "{:>10} {step}", start.elapsed().as_micros()).ok();
    }
}

/// [`mark`] once: `done` says whether the step was marked already, and is set now. For a step of a loop (the first draw).
pub fn mark_first(step: &str, done: &mut bool) {
    if !*done {
        *done = true;
        mark(step);
    }
}
