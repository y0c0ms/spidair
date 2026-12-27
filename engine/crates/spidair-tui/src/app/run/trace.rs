//! `SPIDAIR_INPUT_TRACE`: one line per step of the UI loop (the wait and what it returned, each terminal event read and
//! applied with its duration, each draw), each with the microseconds since the first line. For finding where a paste or a
//! key press goes: the raw events (kind, code, modifiers, state, as crossterm reports them) are the first lines of a burst (the
//! first 64 of each burst, see `inbox::TRACED_RECORDS`; the burst's own line counts the rest).
//! `1` appends the lines to `spidair.log`; any other value is a file the lines are appended to. Off, and free, unless set.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

enum Sink {
    /// `spidair.log`, through the library log hook the host sets.
    Log,
    File(Mutex<File>),
}

static SINK: OnceLock<Option<Sink>> = OnceLock::new();
static START: OnceLock<Instant> = OnceLock::new();

fn sink() -> Option<&'static Sink> {
    SINK.get_or_init(|| {
        let value = std::env::var_os("SPIDAIR_INPUT_TRACE")?;
        if value == "1" {
            return Some(Sink::Log);
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(value)
            .ok()
            .map(|file| Sink::File(Mutex::new(file)))
    })
    .as_ref()
}

/// Whether the trace is on.
pub(in crate::app) fn enabled() -> bool {
    sink().is_some()
}

/// Appends the line `what` builds, when the trace is on. The closure is not called otherwise.
pub(in crate::app) fn line(what: impl FnOnce() -> String) {
    let Some(sink) = sink() else { return };
    let start = START.get_or_init(Instant::now);
    let text = format!("{:>10} {}", start.elapsed().as_micros(), what());
    match sink {
        Sink::Log => spidair_types::log_line(&format!("input-trace {text}")),
        Sink::File(file) => {
            if let Ok(mut file) = file.lock() {
                writeln!(file, "{text}").ok();
            }
        }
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
        Msg::BrowserNews => "browser-news".into(),
        #[cfg(not(unix))]
        Msg::Input(_) => "input".into(),
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    use super::super::Msg;
    use super::label;

    /// The trace is how a wake-up without a reason is found: each line says which message came, a key with what it was.
    #[test]
    fn a_trace_line_names_the_message() {
        assert_eq!(label(&Msg::BrowserNews), "browser-news");
        assert_eq!(label(&Msg::AgentDone), "agent-done");
        assert_eq!(label(&Msg::UiDone), "ui-done");
        let key = label(&Msg::Term(Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))));
        assert!(key.starts_with("term Key(") && key.contains("Tab"), "{key}");
    }
}
