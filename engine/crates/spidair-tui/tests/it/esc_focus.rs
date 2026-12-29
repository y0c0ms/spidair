//! Esc and the keys' owner through the app: Esc goes back toward the prompt from any depth and never stops a run in the
//! press that moves the keys; only the second Esc at the prompt, on an empty editor, within a second stops it. A `/`
//! typed in the side column goes to the prompt unless the column's filter takes it. The prompt frame names who holds the
//! keys. Timing runs on explicit clocks.

use spidair_tui::app::UiRequest;
use spidair_types::Message;
use spidair_types::UserMessage;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand};
use spidair_tui::commands::CommandData;
use spidair_tui::theme::Token;
use spidair_types::AgentEvent;
use spidair_types::ThinkingLevel;

const NONE: KeyModifiers = KeyModifiers::NONE;
const ALT: KeyModifiers = KeyModifiers::ALT;
const WIDTH: u16 = 100;
const HEIGHT: u16 = 30;

fn press_at(app: &mut App, code: KeyCode, mods: KeyModifiers, now: Instant) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, mods)), now)
}

fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) -> Option<AppCommand> {
    press_at(app, code, mods, Instant::now())
}

fn esc(app: &mut App, now: Instant) -> Option<AppCommand> {
    press_at(app, KeyCode::Esc, NONE, now)
}

fn typed(app: &mut App, text: &str, now: Instant) {
    for c in text.chars() {
        assert_eq!(press_at(app, KeyCode::Char(c), NONE, now), None, "typing {c}");
    }
}

/// Alt+`c`: a side panel key (alt+4 is the Git tab, alt+3 Files, alt+1 Agents). The app takes the side keys once it has
/// drawn a frame, so the frame is drawn first, as a terminal does.
fn alt(app: &mut App, c: char) {
    draw(app);
    press(app, KeyCode::Char(c), ALT);
}

/// The buffer of a drawn frame.
fn draw(app: &mut App) -> ratatui::buffer::Buffer {
    let mut term = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

/// The screen as text, trailing blanks trimmed.
fn screen(app: &mut App) -> String {
    let buf = draw(app);
    (0..HEIGHT)
        .map(|y| {
            let row: String = (0..WIDTH).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The first cell of `needle` on screen, as `(x, y)`.
fn find(app: &mut App, needle: &str) -> Option<(u16, u16)> {
    let buf = draw(app);
    (0..HEIGHT).find_map(|y| {
        let row: String = (0..WIDTH).map(|x| buf[(x, y)].symbol()).collect();
        let byte = row.find(needle)?;
        let x = u16::try_from(row[..byte].chars().count()).ok()?;
        Some((x, y))
    })
}

fn running_app() -> App {
    let mut app = App::new(Theme::default());
    app.handle_agent(&AgentEvent::AgentStart, Instant::now());
    assert!(app.is_running());
    app
}

#[test]
fn the_incident_three_escapes_leave_the_git_filter_and_the_panel_without_stopping_the_run() {
    let mut app = running_app();
    let now = Instant::now();
    alt(&mut app, '4');
    assert!(app.side().focused(), "alt+4 gives the side column the keys");
    // The Git list's `/` opens its filter; the letters after it are the filter's.
    typed(&mut app, "/", now);
    typed(&mut app, "zq", now);
    assert!(screen(&mut app).contains("zq"), "the filter took the letters");

    assert_eq!(esc(&mut app, now), None, "esc 1 leaves the filter field");
    assert!(app.side().focused(), "the column keeps the keys after the field");
    assert_eq!(esc(&mut app, now), None, "esc 2 moves the keys to the prompt");
    assert!(!app.side().focused(), "esc 2 gave the keys back");
    assert_eq!(
        esc(&mut app, now),
        Some(AppCommand::InterruptTools),
        "esc 3 is the prompt's first: it arms the stop and aborts nothing"
    );
    assert!(app.is_running(), "the run goes on");
    assert!(
        screen(&mut app).contains("esc again to stop the run"),
        "the frame says what the next esc does"
    );
    assert_eq!(
        esc(&mut app, now),
        Some(AppCommand::Abort),
        "a second esc at the prompt within a second stops it"
    );
}

#[test]
fn a_second_escape_after_the_window_only_arms_the_stop_again() {
    let mut app = running_app();
    let start = Instant::now();
    assert_eq!(esc(&mut app, start), Some(AppCommand::InterruptTools));
    let late = start + Duration::from_millis(1200);
    assert_eq!(
        esc(&mut app, late),
        Some(AppCommand::InterruptTools),
        "1.2 s later is a first press again"
    );
    let soon = late + Duration::from_millis(300);
    assert_eq!(esc(&mut app, soon), Some(AppCommand::Abort));
}

#[test]
fn the_stop_hint_leaves_the_frame_after_its_window() {
    let mut app = running_app();
    let now = Instant::now();
    assert_eq!(esc(&mut app, now), Some(AppCommand::InterruptTools));
    assert!(screen(&mut app).contains("esc again to stop the run"));
    app.tick(now + Duration::from_millis(1100));
    assert!(
        !screen(&mut app).contains("esc again to stop the run"),
        "the hint expired"
    );
}

#[test]
fn escape_with_text_in_the_prompt_does_not_stop_the_run() {
    let mut app = running_app();
    let now = Instant::now();
    typed(&mut app, "draft", now);
    assert_eq!(esc(&mut app, now), None);
    assert_eq!(esc(&mut app, now), None, "an editor with text keeps the run");
    assert!(app.is_running());
    assert_eq!(app.editor_mut().text(), "draft");
}

#[test]
fn escape_closes_a_dialog_and_the_next_escapes_still_need_two_presses() {
    let mut app = running_app();
    let now = Instant::now();
    typed(&mut app, "/hotkeys", now);
    assert_eq!(
        press_at(&mut app, KeyCode::Enter, NONE, now),
        None,
        "/hotkeys opens its list"
    );
    assert_eq!(esc(&mut app, now), None, "esc closes the list, the run goes on");
    assert!(app.is_running());
    assert_eq!(
        esc(&mut app, now),
        Some(AppCommand::InterruptTools),
        "at the prompt, the first esc interrupts the tool and arms the stop"
    );
    assert_eq!(esc(&mut app, now), Some(AppCommand::Abort));
}

#[test]
fn a_slash_and_a_command_name_in_the_git_list_go_to_the_prompt() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    alt(&mut app, '4');
    typed(&mut app, "/rename shelf", now);
    assert_eq!(app.editor_mut().text(), "/rename shelf", "the prompt has the text");
    assert!(!app.side().focused(), "the keys moved to the prompt");
    let shown = screen(&mut app);
    assert!(!shown.contains("keys:"), "the prompt has the keys again: {shown}");
}

#[test]
fn a_slash_in_the_git_list_without_a_command_name_opens_the_filter() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    alt(&mut app, '4');
    typed(&mut app, "/zq", now);
    assert_eq!(app.editor_mut().text(), "", "nothing went to the prompt");
    assert!(app.side().focused(), "the column keeps the keys");
    assert!(screen(&mut app).contains("zq"), "the filter took the text");
}

#[test]
fn a_slash_in_a_tab_without_a_filter_goes_to_the_prompt() {
    let mut app = App::new(Theme::default());
    leave_welcome(&mut app);
    let now = Instant::now();
    alt(&mut app, '1');
    assert!(app.side().focused());
    typed(&mut app, "/x", now);
    assert_eq!(app.editor_mut().text(), "/x");
    assert!(!app.side().focused(), "the prompt took the focus");
}

#[test]
fn the_owner_of_the_keys_is_named_on_the_prompt_frame_in_the_accent_colour() {
    let mut app = App::new(Theme::default());
    let theme = Theme::default();
    let at_rest = screen(&mut app);
    assert!(!at_rest.contains("keys:"), "no owner at rest: {at_rest}");
    alt(&mut app, '4');
    let shown = screen(&mut app);
    assert!(
        shown.contains("keys: side panel · Git"),
        "the frame names the Git tab: {shown}"
    );
    assert!(
        shown.contains("esc to prompt"),
        "the frame says how to get the keys back"
    );
    let (x, y) = find(&mut app, "keys:").expect("the owner is drawn");
    let fg = draw(&mut app)[(x, y)].fg;
    assert_eq!(fg, theme.color(Token::Accent), "the owner is in the accent colour");
    assert_ne!(fg, Color::Reset);
    press(&mut app, KeyCode::Esc, NONE);
    assert!(!screen(&mut app).contains("keys:"), "the owner goes with the keys");
}

/// A conversation is open: the welcome screen's alt+1 to alt+3 are the side tabs' keys again (they resume sessions on
/// the welcome).
fn leave_welcome(app: &mut App) {
    app.handle_ui(
        UiRequest::ReplaceTranscript(vec![AgentEvent::MessageEnd {
            message: Box::new(Message::User(UserMessage::new("hi".to_owned()))),
        }]),
        Instant::now(),
    );
}

/// The Agents tab with one subagent run in it: the Esc regression the operator reported on Agents (issue 40) is checked
/// with a run on show, since an empty tab was the first thing tried.
fn app_with_one_run() -> App {
    use spidair_subagents::{RunNode, RunStatus};
    use std::path::PathBuf;
    let run = RunNode {
        cost_usd: 0.0,
        subtree_tokens: 0,
        subtree_cost_usd: 0.0,
        allocation: None,
        pid: None,
        id: "run-a".to_owned(),
        parent: None,
        agent: "explore".to_owned(),
        model: None,
        thinking: None,
        task: "task of run-a".to_owned(),
        status: RunStatus::Running,
        depth: 0,
        cwd: PathBuf::from("/tmp"),
        worktree: None,
        output: PathBuf::from("/tmp/out"),
        started_ms: 1_000,
        ended_ms: None,
        turns: 1,
        tool_calls: 0,
        tokens: 0,
        cache_read: 0,
        activity: "reading".to_owned(),
        question: None,
        children: Vec::new(),
    };
    let mut app = App::new(Theme::default());
    leave_welcome(&mut app);
    app.handle_ui(UiRequest::SetRuns(vec![run]), Instant::now());
    app
}

/// Esc returns the keys to the prompt from the Agents tab, with and without a run on show, after Tab and Shift+Tab (the
/// Agents tab has one pane, so they change nothing).
#[test]
fn esc_returns_the_keys_from_agents_with_and_without_a_run() {
    for mut app in [Box::new(App::new(Theme::default())), Box::new(app_with_one_run())] {
        leave_welcome(&mut app);
        alt(&mut app, '1');
        draw(&mut app);
        assert!(app.side().focused(), "alt+1 gives Agents the keys");
        press(&mut app, KeyCode::Tab, NONE);
        assert!(app.side().focused(), "tab leaves the keys with Agents");
        press(&mut app, KeyCode::BackTab, NONE);
        assert!(app.side().focused(), "shift+tab leaves the keys with Agents");
        press(&mut app, KeyCode::Esc, NONE);
        assert!(!app.side().focused(), "esc gives the keys back from Agents");
        assert!(!screen(&mut app).contains("keys:"), "the frame has the keys again");
    }
}

/// Shift+Tab with a side tab focused never changes the thinking level: the tab owns the key (Agents has no inner pane,
/// so nothing moves), and the prompt's cycle comes back once Esc gives the keys to the prompt.
#[test]
fn shift_tab_on_a_focused_side_tab_does_not_cycle_the_thinking_level() {
    let mut app = App::new(Theme::default());
    app.handle_ui(
        UiRequest::SetCommandData(Box::new(CommandData {
            thinking: Some("low".into()),
            thinking_levels: vec![ThinkingLevel::Off, ThinkingLevel::Low, ThinkingLevel::High],
            ..CommandData::default()
        })),
        Instant::now(),
    );
    leave_welcome(&mut app);
    alt(&mut app, '1');
    assert!(app.side().focused());
    assert_eq!(press(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT), None);
    assert!(app.side().focused(), "the Agents tab keeps the keys");
    assert!(
        !screen(&mut app).contains("Thinking level:"),
        "no level change on screen"
    );

    esc(&mut app, Instant::now());
    assert_eq!(
        press(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT),
        Some(AppCommand::SetThinking(ThinkingLevel::High)),
        "with the prompt's keys, shift+tab cycles the level again"
    );
}

/// Esc returns the keys to the prompt from every tab (alt+1 to alt+7; the Browser tab is opt-in and has its own keys).
#[test]
fn esc_returns_the_keys_to_the_prompt_from_every_tab() {
    let mut app = App::new(Theme::default());
    leave_welcome(&mut app);
    for digit in '1'..='7' {
        alt(&mut app, digit);
        assert!(app.side().focused(), "alt+{digit} gives the tab the keys");
        press(&mut app, KeyCode::Esc, NONE);
        assert!(!app.side().focused(), "esc gives the keys back from tab alt+{digit}");
        assert!(
            !screen(&mut app).contains("keys:"),
            "the frame has the keys again after alt+{digit}"
        );
    }
}

/// The frame names the tab with the keys and, on a tab with more than one pane, the pane that has them.
#[test]
fn the_frame_names_each_tabs_pane() {
    let mut app = App::new(Theme::default());
    leave_welcome(&mut app);
    for (digit, expected) in [
        ('1', "keys: side panel · Agents"),
        ('2', "keys: side panel · Diagrams"),
        ('3', "keys: side panel · Files · list"),
        ('4', "keys: side panel · Git · changes"),
        ('5', "keys: side panel · Todo"),
        ('6', "keys: side panel · Jobs · list"),
        ('7', "keys: side panel · Board"),
    ] {
        alt(&mut app, digit);
        assert!(
            screen(&mut app).contains(expected),
            "alt+{digit} frame names `{expected}`"
        );
        press(&mut app, KeyCode::Esc, NONE);
    }
}

/// Tab and Shift+Tab move the keys through the Files tab's panes (list, path bar, search bar) and the frame follows.
#[test]
fn tab_and_shift_tab_cycle_the_files_panes() {
    let mut app = App::new(Theme::default());
    leave_welcome(&mut app);
    alt(&mut app, '3');
    assert!(screen(&mut app).contains("· Files · list"));
    press(&mut app, KeyCode::Tab, NONE);
    assert!(
        screen(&mut app).contains("· Files · search"),
        "tab goes to the search field"
    );
    press(&mut app, KeyCode::BackTab, NONE);
    assert!(
        screen(&mut app).contains("· Files · list"),
        "shift+tab goes back to the list"
    );
    press(&mut app, KeyCode::BackTab, NONE);
    assert!(
        screen(&mut app).contains("· Files · search"),
        "shift+tab from the list goes to the search bar"
    );
    press(&mut app, KeyCode::BackTab, NONE);
    assert!(
        screen(&mut app).contains("· Files · list"),
        "shift+tab from the search bar goes back to the list"
    );
    assert!(app.side().focused(), "the column keeps the keys through its panes");
}

/// Tab and Shift+Tab move the keys between the Jobs tab's list and its filter line.
#[test]
fn tab_and_shift_tab_cycle_the_jobs_filter() {
    let mut app = App::new(Theme::default());
    leave_welcome(&mut app);
    alt(&mut app, '6');
    press(&mut app, KeyCode::Tab, NONE);
    assert!(
        screen(&mut app).contains("· Jobs · filter"),
        "tab goes to the filter line"
    );
    press(&mut app, KeyCode::BackTab, NONE);
    assert!(
        screen(&mut app).contains("· Jobs · list"),
        "shift+tab goes back to the list"
    );
}

/// A tab with one pane keeps Tab as it was: the panel does not use it (it goes on to the prompt), and the frame names no
/// pane.
#[test]
fn tab_on_a_one_pane_tab_still_goes_to_the_prompt() {
    let mut app = App::new(Theme::default());
    leave_welcome(&mut app);
    // The Todo tab without a reminders file is one pane.
    alt(&mut app, '5');
    press(&mut app, KeyCode::Tab, NONE);
    assert!(
        screen(&mut app).contains("keys: side panel · Todo"),
        "the column keeps the keys"
    );
    assert!(
        !screen(&mut app).contains("Todo · "),
        "no pane is named on a one-pane tab"
    );
}

/// Alt+V is the prompt's voice key: a file open in the main area has the keys until Esc gives them back.
#[test]
fn the_voice_key_waits_while_the_file_pane_has_the_keys() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("a.txt");
    std::fs::write(&file, "alpha\n").expect("write");
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    typed(&mut app, &format!("/edit {}", file.display()), now);
    assert_eq!(press_at(&mut app, KeyCode::Enter, NONE, now), None);

    assert_eq!(press(&mut app, KeyCode::Char('v'), ALT), None, "the pane has the keys");
    assert_eq!(esc(&mut app, now), None, "esc gives them to the prompt");
    let sent = press(&mut app, KeyCode::Char('v'), ALT);
    assert!(matches!(sent, Some(AppCommand::Voice(_))), "{sent:?}");
}

/// `/model` typed in a side list as a search must not take the place of what is in the prompt.
#[test]
fn a_command_name_in_a_side_list_leaves_a_prompt_draft_alone() {
    let mut app = running_app();
    let now = Instant::now();
    leave_welcome(&mut app);
    app.editor_mut().set_text("half a sentence");
    alt(&mut app, '4');
    typed(&mut app, "/rename", now);
    assert_eq!(app.editor_mut().text(), "half a sentence");
}
