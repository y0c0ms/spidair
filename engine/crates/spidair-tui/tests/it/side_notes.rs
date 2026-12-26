//! The Notes tab's keys from the app: choosing the tab with the pointer hands it the keys, so `n` starts a note
//! instead of typing in the prompt; ctrl+n starts one from anywhere but a focused edit pane, and types nothing into the
//! prompt. The tab's own list, the `+` row and the store are tested in `panel::side::notes`; these are the screens.
//!
//! The screenshots are of the whole app on a `TestBackend`, the Notes folder in a tempdir: the tab scans and writes on
//! its own threads, so a frame is drawn until the row it waits for is there.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::Theme;
use spidair_tui::app::{App, UiRequest};
use spidair_tui::panel::settings::PanelSettings;
use spidair_tui::panel::side::icons::{self, ViewIcon};
use spidair_tui::prompt_frame::icons::IconMode;

/// Wide enough for the strip to hold every tab: the Notes slot must be on screen to click it.
const WIDE: (u16, u16) = (160, 40);
/// Below the 80 columns a side column needs: the column takes the body over.
const SMALL: (u16, u16) = (70, 30);

/// A git call for the repo fixture.
fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("run git");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// A repository with one committed file, so the edit pane has one changed file to open.
fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    git(dir.path(), &["config", "user.name", "test"]);
    git(dir.path(), &["config", "user.email", "test@example.com"]);
    fs::write(dir.path().join("a.txt"), "one\n").expect("write");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "init"]);
    dir
}

fn run() -> RunNode {
    RunNode {
        pid: None,
        id: "scout-1".into(),
        parent: None,
        agent: "runner".into(),
        model: None,
        thinking: None,
        task: "map the crate".into(),
        status: RunStatus::Running,
        depth: 0,
        cwd: "/w".into(),
        worktree: None,
        output: "/w/out.md".into(),
        started_ms: 1_700_000_000_000,
        ended_ms: None,
        turns: 2,
        tool_calls: 4,
        tokens: 3_400,
        cache_read: 0,
        cost_usd: 0.0,
        subtree_tokens: 0,
        subtree_cost_usd: 0.0,
        allocation: None,
        activity: "reading src/lib.rs".into(),
        question: None,
        children: vec![],
    }
}

/// An app on `dir`: the Notes tab points at its `.spidair/notes/` and the column is drawn.
fn app_in(dir: &Path) -> App {
    let mut app = App::new(Theme::default())
        .with_panel_settings(PanelSettings::default().with_low_motion(true))
        .with_session_cwd(dir.to_path_buf());
    app.handle_ui(UiRequest::SetRuns(vec![run()]), Instant::now());
    draw(&mut app, WIDE.0, WIDE.1);
    app
}

fn draw(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

/// The whole screen as text, trailing blanks cut per row.
fn screen(app: &mut App, width: u16, height: u16) -> String {
    let buf = draw(app, width, height);
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now());
}

fn click(app: &mut App, x: u16, y: u16, width: u16, height: u16) {
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_terminal(
            Event::Mouse(MouseEvent {
                kind,
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            }),
            Instant::now(),
        );
        // The app draws between the events of a real click: the hit rectangles follow that frame.
        draw(app, width, height);
    }
}

/// The screen cell of the Notes tab's glyph in the header strip: the last one (the strip is at the right; the header's
/// own left part shows the current view's glyph).
fn notes_glyph(app: &mut App, width: u16, height: u16) -> (u16, u16) {
    let buf = draw(app, width, height);
    let glyph = icons::glyph(ViewIcon::Notes, IconMode::Unicode);
    let x = (0..width)
        .rev()
        .find(|&x| buf[(x, 0)].symbol() == glyph)
        .expect("the Notes glyph is in the strip");
    (x, 0)
}

/// Draws frames until the screen shows `text`.
fn wait_for(app: &mut App, width: u16, height: u16, text: &str) -> String {
    let mut drawn = String::new();
    for _ in 0..400 {
        app.tick(Instant::now());
        drawn = screen(app, width, height);
        if drawn.contains(text) {
            return drawn;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("the screen never showed {text:?}:\n{drawn}");
}

/// Whether the Notes tab's new-note row is open.
fn composing(drawn: &str) -> bool {
    drawn.contains("new note:")
}

#[test]
fn clicking_the_notes_tab_then_n_starts_a_note_instead_of_typing() {
    let dir = repo();
    let mut app = app_in(dir.path());
    let (x, y) = notes_glyph(&mut app, WIDE.0, WIDE.1);
    click(&mut app, x, y, WIDE.0, WIDE.1);
    assert_eq!(app.side().current_id(), Some("notes"), "the click chose the tab");
    assert!(
        app.side().focused(),
        "choosing the tab hands it the keys, as alt+6 does"
    );

    key(&mut app, KeyCode::Char('n'), KeyModifiers::NONE);
    let drawn = wait_for(&mut app, WIDE.0, WIDE.1, "new note:");
    assert!(composing(&drawn), "n opened the tab's new-note row:\n{drawn}");
    assert_eq!(app.editor_mut().text(), "", "the n never reached the prompt:\n{drawn}");
}

#[test]
fn ctrl_n_from_the_prompt_starts_a_note_and_types_nothing() {
    let dir = repo();
    let mut app = app_in(dir.path());
    // The prompt has the keys: this is the operator typing a message when the note idea arrives.
    assert!(!app.side().focused());
    key(&mut app, KeyCode::Char('n'), KeyModifiers::CONTROL);
    let drawn = wait_for(&mut app, WIDE.0, WIDE.1, "new note:");
    assert_eq!(app.side().current_id(), Some("notes"), "ctrl+n showed the tab");
    assert!(composing(&drawn), "ctrl+n opened the new-note row:\n{drawn}");
    assert_eq!(app.editor_mut().text(), "", "and put no text in the prompt:\n{drawn}");
}

#[test]
fn ctrl_n_with_the_edit_pane_focused_starts_no_note() {
    let dir = repo();
    let mut app = app_in(dir.path());
    fs::write(dir.path().join("a.txt"), "one changed\n").expect("write");
    key(&mut app, KeyCode::Char('e'), KeyModifiers::CONTROL | KeyModifiers::ALT);
    let drawn = wait_for(&mut app, WIDE.0, WIDE.1, "reloaded ");
    assert!(drawn.contains("a.txt"), "the pane opened on the changed file:\n{drawn}");

    key(&mut app, KeyCode::Char('n'), KeyModifiers::CONTROL);
    let after = screen(&mut app, WIDE.0, WIDE.1);
    assert!(!composing(&after), "the focused pane kept the key:\n{after}");
    assert_eq!(app.editor_mut().text(), "", "nothing was typed either:\n{after}");
    assert!(after.contains("a.txt"), "the pane is still there:\n{after}");
}

#[test]
fn ctrl_n_on_a_narrow_screen_still_reaches_the_tab() {
    let dir = repo();
    let mut app = app_in(dir.path());
    // The app has drawn the narrow screen when the key arrives: only the rail shows, and ctrl+n must still reach the tab.
    draw(&mut app, SMALL.0, SMALL.1);
    key(&mut app, KeyCode::Char('n'), KeyModifiers::CONTROL);
    let drawn = wait_for(&mut app, SMALL.0, SMALL.1, "new note:");
    assert_eq!(app.side().current_id(), Some("notes"), "{drawn}");
    assert_eq!(app.editor_mut().text(), "", "{drawn}");
}
