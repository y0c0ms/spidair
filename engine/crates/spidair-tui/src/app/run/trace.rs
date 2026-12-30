//! `SPIDAIR_INPUT_TRACE=<file>`: one line per step of the UI loop (the wait and what it returned, each terminal event
//! applied with its duration, each draw), each with the microseconds since the first line. For finding where the UI
//! thread spends the time a paste or a key press waits. Off, and free, unless the variable is set.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static SINK: OnceLock<Option<Mutex<File>>> = OnceLock::new();
static START: OnceLock<Instant> = OnceLock::new();

fn sink() -> Option<&'static Mutex<File>> {
    SINK.get_or_init(|| {
        std::env::var_os("SPIDAIR_INPUT_TRACE")
            .and_then(|path| OpenOptions::new().create(true).append(true).open(path).ok())
            .map(Mutex::new)
    })
    .as_ref()
}

/// Whether the trace is on.
pub(in crate::app) fn enabled() -> bool {
    sink().is_some()
}

/// Appends the line `what` builds, when the trace is on. The closure is not called otherwise.
pub(in crate::app) fn line(what: impl FnOnce() -> String) {
    let Some(file) = sink() else { return };
    let start = START.get_or_init(Instant::now);
    if let Ok(mut file) = file.lock() {
        writeln!(file, "{:>10} {}", start.elapsed().as_micros(), what()).ok();
    }
}

/// What a message is, for a trace line: the terminal event's kind, or the message's name.
pub(super) fn label(msg: &super::Msg) -> String {
    use super::Msg;
    match msg {
        Msg::Term(event) => {
            let text = format!("{event:?}");
            let shown: String = text.chars().take(60).collect();
            format!("term {shown}")
        }
        Msg::Agent(_) => "agent".into(),
        Msg::Ui(_) => "ui".into(),
        Msg::Plan(_) => "plan".into(),
        Msg::AgentDone => "agent-done".into(),
        Msg::UiDone => "ui-done".into(),
        #[cfg(not(unix))]
        Msg::Input(_) => "input".into(),
    }
}
