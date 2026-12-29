//! What a panic does to the screen of the running app, in a pty. A panic that is caught (an extension's handler) is a line in
//! `spidair.log` and the app goes on; one of the thread that draws ends the app, gives the terminal back and says why.
//!
//! The app runs as a child (this test binary, `child_run`, selected by `--exact`), with a test-only extension or side tab.
//! Unix only (pseudo-terminals).

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::any::Any;
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::Value;
use spidair::{run_with_args, run_with_args_and_views};
use spidair_ext::event::{EventName, HostEvent};
use spidair_ext::registry::{Cx, Extension};
use spidair_testkit::mock_anthropic::Reply;
use spidair_tui::panel::side::{RenderCtx, SideView, ViewIcon};

use crate::interactive_pty::{Harness, MODEL, Term};

/// Which part panics in the child; unset, `child_run` does nothing.
const CHILD_VAR: &str = "SPIDAIR_PANIC_CHILD";
/// Leaves the alternate screen: the terminal is given back.
const GIVEN_BACK: &str = "\x1b[?1049l";
const WAIT: Duration = Duration::from_secs(20);
const MANIFEST: &str = r#"id = "panics"
name = "Panics"
version = "0.1.0"
api = "^1"
default_on = true
description = "Test-only user extension, compiled into the test binary."
"#;

/// A user extension that panics at the end of each turn.
struct Panics;

impl Extension for Panics {
    fn name(&self) -> &'static str {
        "panics"
    }
    fn handles(&self, name: EventName) -> bool {
        name == EventName::TurnEnd
    }
    fn on_event(&mut self, _event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
        panic!("the extension broke")
    }
}

/// A side tab that panics when it is drawn.
struct BadTab;

impl SideView for BadTab {
    fn id(&self) -> &'static str {
        "bad"
    }
    fn title(&self) -> &'static str {
        "Bad"
    }
    fn icon(&self) -> ViewIcon {
        ViewIcon::Server
    }
    fn render(&mut self, _area: Rect, _buf: &mut Buffer, _cx: &RenderCtx<'_>) {
        panic!("the tab broke")
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// The child: runs the app with the part the parent named. Otherwise a no-op.
#[test]
fn child_run() {
    let Some(part) = std::env::var_os(CHILD_VAR) else {
        return;
    };
    let _ = if part == "extension" {
        run_with_args(vec!["spidair"], vec![Box::new(Panics)], vec![MANIFEST])
    } else {
        run_with_args_and_views(vec!["spidair"], || vec![Box::new(BadTab)])
    };
}

fn child(h: &Harness, part: &str) -> Term {
    let exe = std::env::current_exe().unwrap();
    h.spawn_program(
        exe.to_str().unwrap(),
        &["--exact", "panic_pty::child_run", "--nocapture", "--test-threads=1"],
        &[(CHILD_VAR, part)],
    )
}

/// Waits until `spidair.log` has `text`.
fn wait_logged(term: &Term, text: &str) {
    let begun = Instant::now();
    while !term.log_text().contains(text) {
        assert!(
            begun.elapsed() < WAIT,
            "{text:?} is not in the log:\n{}\nscreen:\n{}",
            term.log_text(),
            term.screen()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_caught_panic_leaves_the_screen_to_the_app() {
    let h = Harness::new(vec![Reply::Text("The run goes on.".into())]);
    let mut term = child(&h, "extension");
    term.wait_for(MODEL);
    term.type_line("hello");
    term.wait_for("The run goes on.");
    wait_logged(&term, "the extension broke");
    // Long enough for a frame after the last panic.
    term.wait_settled(Duration::from_millis(300));
    let raw = term.raw();
    assert!(!raw.contains(GIVEN_BACK), "the terminal was given back under the app");
    assert!(!raw.contains("panic in thread"), "the report was drawn over the app");
    term.quit();
    let raw = term.raw();
    assert!(raw.contains(GIVEN_BACK), "it is given back at the end");
    assert!(!raw.contains("panic in thread"), "an old panic is not the end's reason");
}

#[test]
fn a_panic_of_the_drawing_thread_gives_the_terminal_back_and_says_why() {
    let h = Harness::new(vec![]);
    let mut term = child(&h, "tab");
    // The tab is before the last one, Settings: alt+8.
    term.wait_for(MODEL);
    term.send(b"\x1b8");
    let begun = Instant::now();
    while term.is_running() {
        assert!(begun.elapsed() < WAIT, "the app goes on:\n{}", term.screen());
        std::thread::sleep(Duration::from_millis(20));
    }
    term.wait_for_raw("the tab broke");
    let raw = term.raw();
    let back = raw.find(GIVEN_BACK).unwrap();
    let said = raw.find("panic in thread 'spidair-ui'").unwrap();
    assert!(back < said, "the report is on the normal screen");
    assert!(term.log_text().contains("the tab broke"), "{}", term.log_text());
}
