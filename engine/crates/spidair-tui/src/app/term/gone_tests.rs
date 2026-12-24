//! A terminal that is gone (its window was closed): nothing that is written to it may end the engine with a crash.

use std::io;

use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::Rect;

use super::scroll::ScrollBackend;
use super::{report_panic, set_panic_log};

/// A terminal that refuses every byte.
struct Gone;

impl io::Write for Gone {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

/// ratatui shows the cursor when its terminal is dropped, and prints an error of that to the same terminal, which panics.
#[test]
fn a_cursor_that_cannot_be_shown_is_no_error() {
    let screen = Rect::new(0, 0, 10, 2);
    let gone = ScrollBackend::new(CrosstermBackend::new(Gone), screen).show_cursor();
    assert!(gone.is_ok(), "{gone:?}");
    let mut shown = Vec::new();
    ScrollBackend::new(CrosstermBackend::new(&mut shown), screen)
        .show_cursor()
        .unwrap();
    assert_eq!(shown, b"\x1b[?25h");
}

#[test]
fn a_panic_is_written_to_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("spidair.log");
    set_panic_log(log.clone());
    std::panic::set_hook(Box::new(report_panic));
    assert!(std::thread::spawn(|| panic!("the reason")).join().is_err());
    let text = std::fs::read_to_string(log).unwrap();
    assert!(text.contains("the reason"), "{text}");
}
