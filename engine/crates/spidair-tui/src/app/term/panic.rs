//! What a panic does to the screen. The hook runs for every panic of the process, before anyone can catch it, and most are
//! caught: an extension's handler, a tool's task, a tab's read. The app draws on after those, so the hook writes the report to
//! `spidair.log` and leaves the terminal alone. A panic that is not caught gives it back as it unwinds: the thread that has the
//! terminal drops its `Term`, and the main thread its [`GiveBackOnPanic`]. The report is then said on the normal screen.

use std::cell::Cell;
use std::io::Write as _;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::{Once, OnceLock};

use super::{restore, terminal_taken};

/// Where a panic's report goes (`spidair.log`), set by the host before anything draws.
static LOG: OnceLock<PathBuf> = OnceLock::new();

thread_local! {
    /// The report of this thread's last panic, when a picture had the terminal: said only when the panic is not caught.
    static UNSAID: Cell<Option<String>> = const { Cell::new(None) };
}

/// From here on a panic is reported to the file `path`, and to stderr while nothing draws on the terminal. The first call wins.
pub fn set_panic_log(path: PathBuf) {
    LOG.set(path).ok();
    hook();
}

/// Installs the hook, once.
pub(super) fn hook() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| std::panic::set_hook(Box::new(report)));
}

/// Held by the main thread for as long as the engine runs: when that thread panics, the process ends, so the terminal is given
/// back whoever draws on it.
#[derive(Debug)]
pub struct GiveBackOnPanic;

impl Drop for GiveBackOnPanic {
    fn drop(&mut self) {
        if std::thread::panicking() {
            restore();
            say();
        }
    }
}

/// The panic hook. The report goes to the log; to stderr too, unless the app or the loading screen has the terminal.
fn report(info: &PanicHookInfo<'_>) {
    let report = report_text(info);
    if let Some(path) = LOG.get() {
        append(path, &report);
    }
    if terminal_taken() {
        // A thread that is ending has no storage any more; the log has the report.
        UNSAID.try_with(|unsaid| unsaid.set(Some(report))).ok();
    } else {
        print(&report);
    }
}

/// Not `eprintln!`: it panics when the terminal is gone, and a panic in the hook is an abort.
fn print(report: &str) {
    writeln!(std::io::stderr(), "{report}").ok();
}

/// Says the report of the panic that unwinds this thread, now that the terminal is back. Nothing when none does: the last
/// panic here was caught.
pub(super) fn say() {
    if !std::thread::panicking() {
        return;
    }
    if let Ok(Some(report)) = UNSAID.try_with(Cell::take) {
        print(&report);
    }
}

/// The report of a panic: the thread, the location, the message and a backtrace (forced, so the log has it without
/// `RUST_BACKTRACE`).
fn report_text(info: &PanicHookInfo<'_>) -> String {
    let thread = std::thread::current().name().unwrap_or("unnamed").to_owned();
    let location = info
        .location()
        .map_or_else(|| "unknown location".to_owned(), ToString::to_string);
    let message = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "non-string panic payload".to_owned());
    let backtrace = std::backtrace::Backtrace::force_capture();
    format!("spidair: panic in thread '{thread}' at {location}: {message}\n{backtrace}")
}

/// Appends a panic report to `path`; a log that cannot be written is skipped.
fn append(path: &Path, report: &str) {
    spidair_types::append_log_line(path, report).ok();
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use ratatui::backend::CrosstermBackend;
    use ratatui::layout::Rect;
    use ratatui::{Terminal, TerminalOptions, Viewport};

    use super::super::scroll::ScrollBackend;
    use super::super::{ACTIVE, Term};
    use super::*;

    /// Set to a case, [`child_panics`] panics that way; unset, it does nothing.
    const CASE: &str = "SPIDAIR_TUI_PANIC_CASE";

    /// A process of its own, so that its stderr is the test's to read.
    #[test]
    fn child_panics() {
        let Ok(case) = std::env::var(CASE) else { return };
        hook();
        ACTIVE.store(case != "nothing draws", Ordering::SeqCst);
        let drawing = std::thread::spawn(move || {
            let area = Rect::new(0, 0, 10, 2);
            let backend = ScrollBackend::new(CrosstermBackend::new(Vec::new()), area);
            let viewport = Viewport::Fixed(area);
            // As the app's thread does: it holds the terminal for as long as it draws.
            let _term = Term {
                terminal: Terminal::with_options(backend, TerminalOptions { viewport }).unwrap(),
            };
            if case == "caught" {
                std::panic::catch_unwind(|| panic!("the handler broke")).unwrap_err();
            } else {
                panic!("the drawing broke");
            }
        });
        drop(drawing.join());
    }

    /// What [`child_panics`] wrote to stderr in `case`.
    fn said(case: &str) -> String {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "app::term::panic::tests::child_panics", "--nocapture"])
            .env(CASE, case)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    #[test]
    fn a_panic_is_printed_when_no_picture_has_the_terminal_or_when_it_ends_one() {
        for case in ["nothing draws", "the thread ends"] {
            let report = said(case);
            assert!(report.contains("panic in thread"), "{case}: {report}");
            assert!(report.contains("the drawing broke"), "{case}: {report}");
        }
        let caught = said("caught");
        assert!(!caught.contains("the handler broke"), "printed over the app: {caught}");
    }

    /// The guard of the thread that runs the engine: its panic gives the terminal back, its normal end leaves it alone.
    #[test]
    fn a_panic_of_the_main_thread_gives_the_terminal_back() {
        let run = |panics: bool| {
            ACTIVE.store(true, Ordering::SeqCst);
            let ended = std::thread::spawn(move || {
                let _screen = GiveBackOnPanic;
                assert!(!panics, "the start broke");
            })
            .join();
            assert_eq!(ended.is_err(), panics);
            ACTIVE.swap(false, Ordering::SeqCst)
        };
        assert!(run(false), "another thread still draws");
        assert!(!run(true));
    }

    #[test]
    fn a_panic_report_is_appended_to_the_log_after_earlier_lines() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("spidair.log");
        std::fs::write(&log, "spidair: earlier line\n").unwrap();
        append(&log, "spidair: panic in thread 'spidair-ui' at src/x.rs:1:2: boom");
        let text = std::fs::read_to_string(&log).unwrap();
        // The report has its time and its process before it, as every line of the log.
        let report = text.strip_prefix("spidair: earlier line\n").unwrap();
        assert!(
            report.ends_with("] spidair: panic in thread 'spidair-ui' at src/x.rs:1:2: boom\n")
                && report.lines().count() == 1,
            "{text}"
        );
    }
}
