//! The status line of a command that takes a while: a big session being opened, its tree being read. It says what is
//! waited for, from [`SHOW_AFTER`] on, with the seconds so far; a fast command shows nothing. The command works on another
//! thread than the screen, so the prompt takes keys meanwhile.

use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use spidair_tui::app::{AppCommand, UiRequest};
use tokio::sync::mpsc::UnboundedSender;

/// A command that answers sooner shows no line: it would only flash.
const SHOW_AFTER: Duration = Duration::from_millis(150);
/// How often a line that counts the time is drawn again. The operator sees it move, so it does not look frozen.
pub(crate) const TICK: Duration = Duration::from_millis(100);
/// What the operator waits for during a compaction.
pub(super) const COMPACTING: &str = "Compacting the conversation";
/// The footer key of the line.
const STATUS: &str = "waiting";

/// What the operator waits for while `command` runs; `None` for a command that reads nothing big.
pub(super) fn reason(command: &AppCommand) -> Option<&'static str> {
    match command {
        AppCommand::Resume(_) | AppCommand::ResumeFile(_) | AppCommand::ResumeImport { .. } => {
            Some("Opening the session")
        }
        AppCommand::Tree => Some("Reading the session's tree"),
        AppCommand::TreeTo(_) => Some("Moving in the session's tree"),
        AppCommand::Fork | AppCommand::Clone => Some("Reading the session"),
        AppCommand::SessionInfo => Some("Counting the session"),
        AppCommand::Export(_) | AppCommand::Share => Some("Writing the session"),
        AppCommand::Compact => Some(COMPACTING),
        _ => None,
    }
}

/// The seconds of `elapsed` to one decimal, as the lines show them.
pub(crate) fn seconds(elapsed: Duration) -> String {
    format!("{:.1} s", elapsed.as_secs_f64())
}

/// The line, from its start until it is dropped. A thread of its own draws it: the commands work on the runtime's worker
/// that runs them, where a task made by it would wait for them to end. The thread removes the line as its last message, so
/// no tick can land after the removal.
pub(super) struct Waiting {
    _stop: Sender<()>,
}

impl Waiting {
    pub(super) fn start(ui: UnboundedSender<UiRequest>, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        let started = Instant::now();
        let (stop, stopped) = channel();
        let draw = move || {
            let status = |text| UiRequest::SetStatus {
                key: STATUS.to_owned(),
                text,
            };
            let mut next = SHOW_AFTER;
            while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(next) {
                let line = format!("{reason}\u{2026} {}", seconds(started.elapsed()));
                ui.send(status(Some(line))).ok();
                next = TICK;
            }
            if next == TICK {
                ui.send(status(None)).ok();
            }
        };
        // Without a thread the command runs as it is, with no line.
        thread::Builder::new().name("spidair-waiting".into()).spawn(draw).ok();
        Self { _stop: stop }
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;

    /// Every line sent until the thread has ended (its sender goes with it).
    fn lines(ui: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> Vec<Option<String>> {
        std::iter::from_fn(|| ui.blocking_recv())
            .map(|request| match request {
                UiRequest::SetStatus { key, text } if key == STATUS => text,
                other => panic!("only the line: {other:?}"),
            })
            .collect()
    }

    /// The command holds its thread, as the real ones do.
    #[test]
    fn a_slow_command_names_its_wait_and_the_line_goes_with_it() {
        let (tx, mut rx) = unbounded_channel();
        let waiting = Waiting::start(tx, "Opening the session");
        thread::sleep(SHOW_AFTER + TICK * 4);
        drop(waiting);
        let lines = lines(&mut rx);
        let (last, shown) = lines.split_last().expect("the line was shown");
        assert_eq!(*last, None, "removed at the end");
        assert!(shown.len() >= 2, "{shown:?}");
        assert!(shown.windows(2).all(|w| w[0] != w[1]), "it moves: {shown:?}");
        let first = shown[0].as_deref().unwrap_or_default();
        assert!(first.starts_with("Opening the session\u{2026} 0."), "{first}");
    }

    #[test]
    fn a_fast_command_shows_nothing() {
        let (tx, mut rx) = unbounded_channel();
        drop(Waiting::start(tx, "Opening the session"));
        assert_eq!(lines(&mut rx), Vec::<Option<String>>::new());
    }

    /// A command on a runtime's only worker, as `apply_commands` runs it: the line is drawn while it works.
    #[tokio::test]
    async fn the_line_does_not_wait_for_the_worker_that_runs_the_command() {
        let (tx, mut rx) = unbounded_channel();
        let _waiting = Waiting::start(tx, "Writing the session");
        thread::sleep(SHOW_AFTER + TICK);
        assert!(rx.try_recv().is_ok(), "drawn before the command ended");
    }

    #[test]
    fn a_command_that_reads_much_says_what_it_does() {
        assert_eq!(reason(&AppCommand::Resume("id".into())), Some("Opening the session"));
        assert_eq!(
            reason(&AppCommand::ResumeFile("s.jsonl".into())),
            Some("Opening the session")
        );
        assert_eq!(reason(&AppCommand::Tree), Some("Reading the session's tree"));
        assert_eq!(
            reason(&AppCommand::TreeTo("id".into())),
            Some("Moving in the session's tree")
        );
        assert_eq!(reason(&AppCommand::Fork), Some("Reading the session"));
        assert_eq!(reason(&AppCommand::SessionInfo), Some("Counting the session"));
        assert_eq!(reason(&AppCommand::Share), Some("Writing the session"));
        assert_eq!(reason(&AppCommand::Compact), Some("Compacting the conversation"));
        assert_eq!(reason(&AppCommand::Prompt("hi".into())), None);
    }
}
