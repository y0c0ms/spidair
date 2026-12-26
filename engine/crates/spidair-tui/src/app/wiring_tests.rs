//! The edit pane's wiring into the app shell: the toggle keys, the keys and pastes the pane takes while it has them, Esc
//! back to the prompt, `/edit`'s path resolution, the `OpenEditView` command that never leaves for the host, and the
//! side strip's new tabs (Git `alt+4`, Notes `alt+5`, Todo `alt+6`).
//!
//! Everything goes through [`App::handle_terminal`], as the UI loop does, on an explicit clock and a `TestBackend`
//! screen, so the assertions are the ones the operator would see.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tempfile::TempDir;

use super::{App, AppCommand};
use crate::commands::CommandOutcome;
use crate::theme::Theme;

const NONE: KeyModifiers = KeyModifiers::NONE;
const ALT: KeyModifiers = KeyModifiers::ALT;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;

/// A key press through the terminal, as the UI loop delivers it.
fn press(app: &mut App, code: KeyCode, mods: KeyModifiers, now: Instant) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, mods)), now)
}

/// Types `text` into the prompt, one key at a time.
fn type_text(app: &mut App, text: &str, now: Instant) {
    for c in text.chars() {
        assert_eq!(press(app, KeyCode::Char(c), NONE, now), None, "typing {c}");
    }
}

/// The screen as text, trailing blanks trimmed.
fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect::<Vec<_>>().concat();
            row.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Draws (so the side column and the pane lay out) until the screen shows `needle`: the pane's file read answers on a
/// thread of its own, so the first frames are empty.
fn screen_with(app: &mut App, needle: &str) -> String {
    let start = Instant::now();
    loop {
        app.tick(Instant::now());
        let shown = screen(app, 120, 40);
        if shown.contains(needle) {
            return shown;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "the screen never showed {needle}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A folder with `a.rs` holding `text`, and the app on `now`.
fn file_in_a_folder(text: &str) -> (TempDir, std::path::PathBuf, App, Instant) {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("a.rs");
    fs::write(&file, text).expect("write");
    (dir, file, App::new(Theme::default()), Instant::now())
}

/// `/edit <path>` as the operator types it.
fn open_with_edit(app: &mut App, path: &Path, now: Instant) {
    type_text(app, &format!("/edit {}", path.display()), now);
    assert_eq!(press(app, KeyCode::Enter, NONE, now), None, "Enter runs /edit");
    assert!(app.edit.is_open(), "the pane opened on {}", path.display());
}

#[test]
fn ctrl_alt_e_and_f7_toggle_the_pane_on_its_last_file() {
    let (_dir, file, mut app, now) = file_in_a_folder("fn one() {}\n");
    open_with_edit(&mut app, &file, now);

    assert_eq!(press(&mut app, KeyCode::Char('e'), CTRL | ALT, now), None);
    assert!(!app.edit.is_open(), "ctrl+alt+e closes it");
    assert_eq!(press(&mut app, KeyCode::Char('e'), CTRL | ALT, now), None);
    assert!(app.edit.is_open(), "ctrl+alt+e opens it again");
    assert_eq!(app.edit.path(), Some(file.as_path()), "on its last file");

    assert_eq!(press(&mut app, KeyCode::F(7), NONE, now), None);
    assert!(!app.edit.is_open(), "f7 closes it");
    assert_eq!(press(&mut app, KeyCode::F(7), NONE, now), None);
    assert!(app.edit.is_open(), "f7 opens it again");
    assert_eq!(app.edit.path(), Some(file.as_path()));
}

#[test]
fn a_letter_reaches_the_pane_while_alt_digits_still_switch_the_side_tab() {
    let (_dir, file, mut app, now) = file_in_a_folder("alpha bravo\n");
    open_with_edit(&mut app, &file, now);
    // The pane shows a file that is not a changed file: its contents. The read answers from its own thread.
    screen_with(&mut app, "alpha bravo");

    press(&mut app, KeyCode::Char('i'), NONE, now);
    assert_eq!(press(&mut app, KeyCode::Char('Z'), NONE, now), None);
    assert!(app.edit.dirty(), "the pane's buffer took the letter");
    assert_eq!(app.editor.text(), "", "the prompt got nothing");
    assert!(screen_with(&mut app, "Zalpha bravo").contains("Zalpha bravo"));

    // alt+4 is the panel's, not the pane's, even while the buffer has the keys.
    assert_eq!(press(&mut app, KeyCode::Char('4'), ALT, now), None);
    assert_eq!(app.side.current_id(), Some("git"));
}

#[test]
fn esc_in_the_pane_returns_to_the_prompt_and_leaves_the_pane_open() {
    let (_dir, file, mut app, now) = file_in_a_folder("alpha\n");
    open_with_edit(&mut app, &file, now);
    screen_with(&mut app, "alpha");

    assert_eq!(press(&mut app, KeyCode::Esc, NONE, now), None, "no abort");
    assert!(app.edit.is_open(), "the pane stays open");
    assert!(!app.edit.is_focused(), "the prompt has the keys again");

    type_text(&mut app, "hi", now);
    assert_eq!(app.editor.text(), "hi");
}

#[test]
fn edit_resolves_a_relative_path_against_the_session_folder() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("sub")).expect("mkdir");
    let file = dir.path().join("sub/b.txt");
    fs::write(&file, "bee\n").expect("write");
    let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
    let now = Instant::now();

    open_with_edit(&mut app, Path::new("sub/b.txt"), now);
    assert_eq!(app.edit.path(), Some(file.as_path()));
}

#[test]
fn the_open_edit_view_command_never_leaves_for_the_host() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("a.rs");
    fs::write(&file, "fn main() {}\n").expect("write");
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    let outcome = CommandOutcome::Send(AppCommand::OpenEditView {
        path: Some(file),
        line: Some(1),
    });
    assert_eq!(app.run_outcome(outcome, now), None);
    assert!(app.edit.is_open(), "the app ran it itself");
}

#[test]
fn alt_four_five_and_six_are_git_notes_and_todo() {
    let (_dir, file, mut app, now) = file_in_a_folder("alpha\n");
    // The pane shows, which puts the side column on screen (Files first); the keys need a drawn column.
    open_with_edit(&mut app, &file, now);
    screen_with(&mut app, "alpha");
    assert_eq!(app.side.current_id(), Some("files"), "entering selects Files");

    for (digit, id) in [('4', "git"), ('5', "notes"), ('6', "todo")] {
        assert_eq!(press(&mut app, KeyCode::Char(digit), ALT, now), None);
        assert_eq!(app.side.current_id(), Some(id), "alt+{digit}");
    }
}

#[test]
fn a_question_mark_on_the_empty_prompt_names_the_frame_glyphs_and_is_not_typed() {
    let (_dir, _file, mut app, now) = file_in_a_folder("alpha\n");
    assert_eq!(press(&mut app, KeyCode::Char('?'), NONE, now), None);
    assert_eq!(app.editor.text(), "", "the legend is not typed into the prompt");
    let shown = screen_with(&mut app, "context used");
    assert!(shown.contains("cache hit of input"), "{shown}");
    // With text in the prompt, `?` is a question mark like any other key.
    type_text(&mut app, "why", now);
    press(&mut app, KeyCode::Char('?'), NONE, now);
    assert_eq!(app.editor.text(), "why?");
}

#[test]
fn an_inline_loop_runs_with_the_rest_of_the_prompt_as_its_argument() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    type_text(&mut app, "use /loop until you are done", now);
    assert_eq!(
        press(&mut app, KeyCode::Enter, NONE, now),
        Some(AppCommand::Loop("use until you are done".into()))
    );
}

#[test]
fn an_escaped_or_start_only_token_goes_to_the_agent_as_text() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    type_text(&mut app, "use \\/loop x", now);
    assert_eq!(
        press(&mut app, KeyCode::Enter, NONE, now),
        Some(AppCommand::Prompt("use /loop x".into()))
    );
    type_text(&mut app, "hi /new", now);
    assert_eq!(
        press(&mut app, KeyCode::Enter, NONE, now),
        Some(AppCommand::Prompt("hi /new".into()))
    );
}

#[test]
fn a_mid_line_token_completes_in_place_and_keeps_the_rest_of_the_line() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    type_text(&mut app, "use /lo until", now);
    app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Left, NONE)), now);
    for _ in 0..6 {
        app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Left, NONE)), now);
    }
    assert!(app.completion.is_open(), "the cursor is in the token /lo");
    assert_eq!(press(&mut app, KeyCode::Tab, NONE, now), None);
    assert_eq!(app.editor.text(), "use /loop until");
}

#[test]
fn the_inline_command_token_is_drawn_in_the_accent_colour() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    type_text(&mut app, "use /loop x", now);
    let theme = Theme::default();
    let mut term = Terminal::new(TestBackend::new(40, 8)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    let (x, y) = (0..8)
        .flat_map(|y| (0..40).map(move |x| (x, y)))
        .find(|&(x, y)| buf[(x, y)].symbol() == "/" && buf[(x + 1, y)].symbol() == "l")
        .expect("the token on screen");
    assert_eq!(
        buf[(x, y)].fg,
        theme.fg(crate::theme::Token::Accent).fg.expect("accent colour")
    );
    assert_ne!(
        buf[(x - 1, y)].fg,
        buf[(x, y)].fg,
        "the text before the token keeps its colour"
    );
}

#[test]
fn an_inline_plan_turns_plan_mode_on_and_sends_the_rest_in_it() {
    let mode = spidair_plan::PlanMode::default();
    let (_approver, link) = super::plan::plan_link();
    let mut app = App::new(Theme::default()).with_plan_mode(mode.clone(), link);
    let now = Instant::now();
    type_text(&mut app, "use /plan fix the parser", now);
    assert_eq!(
        press(&mut app, KeyCode::Enter, NONE, now),
        Some(AppCommand::Prompt("use fix the parser".into()))
    );
    assert!(mode.enabled(), "the inline /plan turned plan mode on");
}

#[test]
fn an_alt_enter_follow_up_runs_an_inline_command_like_enter() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_agent(&spidair_types::AgentEvent::AgentStart, now);
    type_text(&mut app, "fix /loop x", now);
    assert_eq!(
        press(&mut app, KeyCode::Enter, ALT, now),
        Some(AppCommand::Loop("fix x".into()))
    );
    type_text(&mut app, "steer me", now);
    assert_eq!(
        press(&mut app, KeyCode::Enter, ALT, now),
        Some(AppCommand::FollowUp("steer me".into()))
    );
}

/// Two Ctrl+C presses are a double press when the second comes within the quit window of the first, not counting the
/// time the UI spent drawing in between: a draw that takes seconds (a long transcript) delays the second press's
/// processing, and used to make a quick double press a single one.
#[test]
fn a_double_ctrl_c_with_a_slow_draw_between_still_quits() {
    let mut app = App::new(Theme::default());
    let t0 = Instant::now();
    assert_eq!(press(&mut app, KeyCode::Char('c'), CTRL, t0), None);
    app.busy += Duration::from_secs(4);
    assert_eq!(
        press(&mut app, KeyCode::Char('c'), CTRL, t0 + Duration::from_millis(200)),
        Some(AppCommand::Quit)
    );
}

/// Without a draw in between, a second press after the window is a first press again.
#[test]
fn a_second_ctrl_c_after_the_window_is_a_first_one() {
    let mut app = App::new(Theme::default());
    let t0 = Instant::now();
    assert_eq!(press(&mut app, KeyCode::Char('c'), CTRL, t0), None);
    assert_eq!(
        press(&mut app, KeyCode::Char('c'), CTRL, t0 + Duration::from_secs(3)),
        None
    );
}

/// `AltGr` on Windows arrives as Ctrl+Alt: the characters it types go into the prompt, not to the shortcut that drops
/// them. The rule is `keys::altgr_text_key`; the bound Ctrl+Alt+E keeps its action (the test above).
#[cfg(windows)]
#[test]
fn an_altgr_character_is_typed_into_the_prompt_on_windows() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    for c in "@{[]}\\~€".chars() {
        assert_eq!(press(&mut app, KeyCode::Char(c), CTRL | ALT, now), None, "AltGr+{c}");
    }
    assert_eq!(app.editor.text(), "@{[]}\\~€");
}

/// Off Windows `AltGr` is the plain character already, so a Ctrl+Alt character stays a chord the prompt does not type.
#[cfg(not(windows))]
#[test]
fn a_ctrl_alt_character_is_not_typed_off_windows() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    assert_eq!(press(&mut app, KeyCode::Char('@'), CTRL | ALT, now), None);
    assert_eq!(app.editor.text(), "");
}

/// Ctrl+Enter is a newline in the prompt, as Ctrl+J is on unix (a line feed on a `ConPTY` is Enter with Control): it does
/// not submit.
#[test]
fn ctrl_enter_is_a_newline_and_does_not_submit() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    assert_eq!(press(&mut app, KeyCode::Char('a'), KeyModifiers::NONE, now), None);
    assert_eq!(
        press(&mut app, KeyCode::Enter, CTRL, now),
        None,
        "Ctrl+Enter does not submit"
    );
    assert_eq!(app.editor.text(), "a\n");
}
