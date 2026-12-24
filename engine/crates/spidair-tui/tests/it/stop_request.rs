//! A stop request from the process (SIGTERM or SIGHUP) ends the UI the way Ctrl+C's quit does: the app reports that it
//! should quit, so the UI thread returns and the terminal is restored.

use std::time::Instant;

use spidair_tui::Theme;
use spidair_tui::app::{App, UiRequest};

#[test]
fn a_stop_request_makes_the_app_quit() {
    let mut app = App::new(Theme::default());
    assert!(!app.should_quit(), "a fresh app does not quit");
    app.handle_ui(UiRequest::Stop, Instant::now());
    assert!(app.should_quit(), "a stop request ends the UI loop");
}
