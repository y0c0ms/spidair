//! Tests of the Jobs tab's shell pane through [`SidePanel`]: the focus and the keys it takes, the chord that gives them
//! back to the prompt, the split's keys and its divider drag.

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tempfile::TempDir;

use super::*;
use crate::panel::side::panel_terminal::default_program;
use crate::panel::side::todo::TodoView;
use crate::panel::side::{SidePanel, SideView, ViewRequest};
use crate::theme::Theme;

const AREA: Rect = Rect::new(0, 0, 80, 30);

/// How long the shell may take to print its prompt, and then a line. A PowerShell start on a loaded Windows runner took
/// over 10 s (CI run 50436499276); the nextest limit of these tests (`.config/nextest.toml`) allows three of these.
const SHELL_WAIT: Duration = Duration::from_secs(60);

/// A Jobs tab in a panel, focused and drawn once (the draw is what tells the tab its shell pane is shown), with a
/// shell in `cwd` for it to run.
fn focused_panel(cwd: &std::path::Path) -> SidePanel {
    let mut view = JobsView::new();
    view.shell = PanelTerminal::new(default_program(), cwd.to_path_buf());
    let mut side = SidePanel::new(vec![Box::new(view)], false);
    side.select("jobs");
    side.set_focused(true);
    draw(&mut side);
    side
}

fn draw(side: &mut SidePanel) {
    let mut buf = Buffer::empty(AREA);
    side.render(AREA, &mut buf, &Theme::default(), Instant::now());
}

fn view(side: &SidePanel) -> &JobsView {
    side.view::<JobsView>().expect("the jobs tab")
}

fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, mods)
}

fn type_text(side: &mut SidePanel, text: &str) {
    for c in text.chars() {
        assert!(
            side.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE)),
            "{c:?} is the shell's"
        );
    }
}

/// Draws and polls until the shell has printed its prompt (see `panel_terminal_tests`' `wait_for_prompt`).
fn wait_for_prompt(side: &mut SidePanel) {
    let deadline = Instant::now() + SHELL_WAIT;
    loop {
        draw(side);
        if view(side).shell.text().lines().any(|line| !line.trim().is_empty()) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the shell printed no prompt; its screen:\n{}",
            view(side).shell.text()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// Draws and polls until the shell's screen has a line equal to `want`.
fn wait_for_shell_line(side: &mut SidePanel, want: &str) {
    let deadline = Instant::now() + SHELL_WAIT;
    loop {
        draw(side);
        let found = view(side).shell.text().lines().any(|line| line.trim_end() == want);
        if found {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the shell did not print {want:?}; its screen:\n{}",
            view(side).shell.text()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// The shell's cursor is drawn while the keys go to the shell, and not while they go to the prompt.
#[cfg(unix)]
#[test]
fn the_cursor_of_the_shell_shows_only_while_the_shell_has_the_keys() {
    use ratatui::style::Modifier;
    let dir = TempDir::new().expect("temp dir");
    let mut shell = PanelTerminal::new("sh".to_owned(), dir.path().to_path_buf());
    shell.start();
    let reversed = |shell: &mut PanelTerminal, focused: bool| {
        let mut buf = Buffer::empty(AREA);
        shell.draw(AREA, &mut buf, &Theme::default(), focused);
        buf.content
            .iter()
            .filter(|cell| cell.modifier.contains(Modifier::REVERSED))
            .count()
    };
    let deadline = Instant::now() + SHELL_WAIT;
    while shell.text().trim().is_empty() {
        reversed(&mut shell, false);
        assert!(Instant::now() < deadline, "the shell printed no prompt");
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(reversed(&mut shell, true), 1, "the cursor");
    assert_eq!(reversed(&mut shell, false), 0);
}

#[test]
fn enter_on_the_shell_focuses_it_and_it_takes_every_key() {
    let dir = TempDir::new().expect("temp dir");
    let mut side = focused_panel(dir.path());
    // ↑ from the first row (there are no rows) selects the shell; enter focuses it.
    assert!(side.handle_key(key(KeyCode::Up, KeyModifiers::NONE)));
    assert!(side.handle_key(key(KeyCode::Enter, KeyModifiers::NONE)));
    assert!(side.modal(), "the shell has the keys");
    wait_for_prompt(&mut side);
    type_text(&mut side, "echo hi");
    assert!(side.handle_key(key(KeyCode::Enter, KeyModifiers::NONE)));
    wait_for_shell_line(&mut side, "hi");
}

#[test]
fn alt_digits_go_to_a_focused_shell_and_change_no_tab() {
    let dir = TempDir::new().expect("temp dir");
    let mut view = JobsView::new();
    view.shell = PanelTerminal::new(default_program(), dir.path().to_path_buf());
    let tabs: Vec<Box<dyn SideView>> = vec![Box::new(TodoView::default()), Box::new(view)];
    let mut side = SidePanel::new(tabs, false);
    side.select("jobs");
    side.set_focused(true);
    draw(&mut side);
    assert!(side.handle_key(key(KeyCode::Up, KeyModifiers::NONE)));
    assert!(side.handle_key(key(KeyCode::Enter, KeyModifiers::NONE)));
    wait_for_prompt(&mut side);
    assert!(side.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::ALT)));
    assert!(side.handle_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::ALT)));
    assert_eq!(
        side.current_id(),
        Some("jobs"),
        "alt+1 and alt+0 went to the shell, not to a tab"
    );
    assert!(side.handle_key(key(KeyCode::Char('\\'), KeyModifiers::CONTROL)));
    assert!(side.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::ALT)));
    assert_eq!(
        side.current_id(),
        Some("todo"),
        "after ctrl+\\ alt+1 is the tab key again"
    );
}

#[test]
fn ctrl_backslash_gives_the_prompt_the_keys_and_the_shell_gets_nothing_more() {
    let dir = TempDir::new().expect("temp dir");
    let mut side = focused_panel(dir.path());
    assert!(side.handle_key(key(KeyCode::Up, KeyModifiers::NONE)));
    assert!(side.handle_key(key(KeyCode::Enter, KeyModifiers::NONE)));
    wait_for_prompt(&mut side);
    type_text(&mut side, "echo before");
    assert!(side.handle_key(key(KeyCode::Enter, KeyModifiers::NONE)));
    wait_for_shell_line(&mut side, "before");

    // The chord is used by the panel; the app then gives the prompt the keys (as its request says).
    assert!(side.handle_key(key(KeyCode::Char('\\'), KeyModifiers::CONTROL)));
    assert_eq!(side.take_request(), Some(ViewRequest::GivePromptKeys));
    side.set_focused(false);
    assert!(!side.modal());

    // The prompt's keys: the panel does not take them, and the shell does not see them.
    for c in "zz".chars() {
        assert!(
            !side.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE)),
            "the prompt has {c:?}"
        );
    }
    thread::sleep(Duration::from_millis(300));
    draw(&mut side);
    assert!(
        !view(&side).shell.text().contains("zz"),
        "the shell got nothing from the prompt's keys"
    );
}

#[test]
fn alt_left_gives_the_prompt_the_keys_too() {
    let dir = TempDir::new().expect("temp dir");
    let mut side = focused_panel(dir.path());
    assert!(side.handle_key(key(KeyCode::Up, KeyModifiers::NONE)));
    assert!(side.handle_key(key(KeyCode::Enter, KeyModifiers::NONE)));
    assert!(side.handle_key(key(KeyCode::Left, KeyModifiers::ALT)));
    assert_eq!(side.take_request(), Some(ViewRequest::GivePromptKeys));
}

#[test]
fn alt_shift_arrows_move_the_split_within_its_range() {
    let dir = TempDir::new().expect("temp dir");
    let mut side = focused_panel(dir.path());
    let before = view(&side).split_pct;
    let mods = KeyModifiers::ALT | KeyModifiers::SHIFT;
    assert!(side.handle_key(key(KeyCode::Down, mods)));
    assert_eq!(view(&side).split_pct, before + SPLIT_STEP_PCT);
    for _ in 0..30 {
        side.handle_key(key(KeyCode::Up, mods));
    }
    assert_eq!(
        view(&side).split_pct,
        *SPLIT_PCT_RANGE.start(),
        "the shell never closes"
    );
    for _ in 0..30 {
        side.handle_key(key(KeyCode::Down, mods));
    }
    assert_eq!(
        view(&side).split_pct,
        *SPLIT_PCT_RANGE.end(),
        "the shell never takes the whole tab"
    );
}

#[test]
fn a_drag_of_the_divider_sets_the_split_and_the_release_ends_it() {
    let dir = TempDir::new().expect("temp dir");
    let mut view = JobsView::new();
    view.shell = PanelTerminal::new(default_program(), dir.path().to_path_buf());
    let body = Rect::new(0, 0, 40, 20);
    let divider = divider_row(body, view.split_pct).expect("a shell pane");
    assert_eq!(
        divider, 9,
        "the shell takes half of the body, its lower rule is the divider"
    );
    let at = |kind, row| MouseEvent {
        kind,
        column: 5,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let wheel = Wheel::default();
    assert!(view.grabs_press(at(MouseEventKind::Down(MouseButton::Left), divider), body));
    assert!(view.on_mouse(at(MouseEventKind::Down(MouseButton::Left), divider), body, wheel));
    assert!(view.on_mouse(at(MouseEventKind::Drag(MouseButton::Left), 14), body, wheel));
    assert_eq!(view.split_pct, 75, "the divider moved to row 14 of 20");
    assert!(view.on_mouse(at(MouseEventKind::Up(MouseButton::Left), 14), body, wheel));
    assert_eq!(view.grip, Grip::Idle);
    // Drags with no press under them change nothing.
    assert_eq!(
        view.shell_mouse(at(MouseEventKind::Drag(MouseButton::Left), 3), body, wheel),
        None
    );
}

#[test]
fn a_body_too_short_for_the_shell_has_no_shell_pane() {
    let (shell, rows) = split(Rect::new(0, 0, 40, 7), 50);
    assert!(shell.is_none());
    assert_eq!(rows, Rect::new(0, 0, 40, 7));
    let (shell, rows) = split(Rect::new(0, 0, 40, 20), 50);
    assert_eq!(shell.map(|r| r.height), Some(10));
    assert_eq!(rows.height, 10);
}

/// Without the kitty keyboard protocol the terminal sends the byte 0x1c, which reads as `ctrl+4`.
#[test]
fn ctrl_backslash_read_as_ctrl_4_leaves_the_shell_too() {
    assert!(is_leave(key(KeyCode::Char('4'), KeyModifiers::CONTROL)));
    assert!(is_leave(key(KeyCode::Char('\\'), KeyModifiers::CONTROL)));
    assert!(!is_leave(key(KeyCode::Char('4'), KeyModifiers::NONE)));
    assert!(!is_leave(key(KeyCode::Char('5'), KeyModifiers::CONTROL)));
}

#[test]
fn a_dragged_divider_lands_on_the_pointer() {
    for height in 20..=60 {
        let area = Rect::new(0, 3, 40, height);
        // The rows the split's range and the two panes' minimums allow.
        for row in area.y + height / 10 + 3..area.y + height * 8 / 10 {
            let pct = pct_for_row(area, row);
            assert_eq!(divider_row(area, pct), Some(row), "height {height}");
        }
    }
}

#[test]
fn the_shell_folder_is_the_session_folder() {
    let mut view = JobsView::new();
    let dir = PathBuf::from("/tmp/spidair-session");
    view.set_shell_cwd(dir.clone());
    assert_eq!(view.shell.cwd, dir);
}

#[test]
fn key_help_lists_the_keys_of_the_pane_that_has_the_focus() {
    let dir = TempDir::new().expect("temp dir");
    let mut side = focused_panel(dir.path());
    let help = |side: &SidePanel| side.view::<JobsView>().expect("the jobs tab").key_help();
    assert_eq!(help(&side)[0].key, "↑↓ j k", "the rows are the default");

    assert!(side.handle_key(key(KeyCode::Up, KeyModifiers::NONE)));
    assert_eq!(help(&side)[0].key, "enter", "the shell as the selection");

    assert!(side.handle_key(key(KeyCode::Enter, KeyModifiers::NONE)));
    assert_eq!(help(&side), FOCUSED_KEYS, "the focused shell lists only the way back");
    assert_eq!(FOCUSED_KEYS[0].key, "ctrl+\\");
}
