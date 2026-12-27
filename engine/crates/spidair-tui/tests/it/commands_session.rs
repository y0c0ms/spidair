//! `/new`, `/resume`, `/tree` and `/compact` driven through the app's table: the host's data comes in as
//! `UiRequest::SetCommandData` (and the sessions as `UiRequest::SetResume`), the typed line runs the command, and the
//! answer is a sent command, a notice or a panel. The host's transcript and editor updates are checked on the screen.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::commands::CommandData;
use spidair_tui::overlay::resume::{ResumeData, SessionRow};
use spidair_types::{AgentEvent, Message, UserMessage};

const NONE: KeyModifiers = KeyModifiers::NONE;

fn session(id: &str, title: &str, age_secs: u64) -> SessionRow {
    SessionRow {
        id: id.into(),
        path: format!("/agent/sessions/--work-proj--/2026-11-20T10-00-00-000Z_{id}.jsonl").into(),
        cwd: "/work/proj".into(),
        title: title.into(),
        age_secs,
        messages: 4,
        model: "claude-sonnet-4".into(),
        tokens: 12_000,
    }
}

/// Three sessions of this folder, newest first.
fn resume_data() -> ResumeData {
    ResumeData {
        folder: "/work/proj".into(),
        sessions: vec![
            session("aa11-newest", "fix the parser", 180),
            session("bb22-middle", "write the docs", 7_200),
            session("cc33-oldest", "first thoughts", 4 * 86_400),
        ],
        sesync: None,
        error: None,
    }
}

/// The command data a `/resume` needs (nothing: the panel asks the host itself).
fn fixture() -> CommandData {
    CommandData::default()
}

fn app_with(data: CommandData) -> App {
    let mut app = App::new(Theme::default());
    app.handle_ui(UiRequest::SetCommandData(Box::new(data)), Instant::now());
    app
}

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, NONE)), Instant::now())
}

/// Types `line` and presses Enter; the command's answer, if any, is returned.
fn run_line(app: &mut App, line: &str) -> Option<AppCommand> {
    for c in line.chars() {
        assert_eq!(press(app, KeyCode::Char(c)), None, "typing {c}");
    }
    press(app, KeyCode::Enter)
}

/// Everything the screen shows, as one string.
fn screen_text(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(80, 16)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..16)
        .flat_map(|y| (0..80).map(move |x| (x, y)))
        .map(|(x, y)| buf[(x, y)].symbol().to_owned())
        .collect()
}

#[test]
fn new_asks_the_host_for_a_new_session() {
    let mut app = app_with(fixture());
    assert_eq!(run_line(&mut app, "/new"), Some(AppCommand::NewSession));
    assert!(!app.should_quit());
}

#[test]
fn tree_asks_the_host_to_open_the_navigator() {
    let mut app = app_with(fixture());
    assert_eq!(run_line(&mut app, "/tree"), Some(AppCommand::Tree));
}

#[test]
fn compact_compacts_and_refuses_instructions_for_now() {
    let mut app = app_with(fixture());
    assert_eq!(run_line(&mut app, "/compact"), Some(AppCommand::Compact));
    assert_eq!(run_line(&mut app, "/compact keep the code"), None);
    assert!(
        screen_text(&mut app).contains("custom instructions are not supported"),
        "the refusal is shown"
    );
}

#[test]
fn resume_opens_the_panel_and_asks_the_host_for_the_sessions() {
    let mut app = app_with(fixture());
    assert_eq!(run_line(&mut app, "/resume"), Some(AppCommand::ResumeData));
    assert_eq!(app.dialogs(), 0, "the panel is not a dialog");
    app.handle_ui(UiRequest::SetResume(Box::new(resume_data())), Instant::now());
    let screen = screen_text(&mut app);
    assert!(screen.contains("fix the parser"), "{screen}");
    assert!(screen.contains("this folder"), "{screen}");
}

#[test]
fn enter_opens_the_selected_session_and_closes() {
    let mut app = app_with(fixture());
    run_line(&mut app, "/resume");
    app.handle_ui(UiRequest::SetResume(Box::new(resume_data())), Instant::now());
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ResumeFile(
            "/agent/sessions/--work-proj--/2026-11-20T10-00-00-000Z_aa11-newest.jsonl".into()
        ))
    );
    assert!(!app.overlay_open(), "the panel closes on the chosen session");
}

#[test]
fn typing_filters_the_list_while_it_listens() {
    let mut app = app_with(fixture());
    run_line(&mut app, "/resume");
    app.handle_ui(UiRequest::SetResume(Box::new(resume_data())), Instant::now());
    for c in "docs".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let screen = screen_text(&mut app);
    assert!(screen.contains("⌕ docs"), "the filter is in the title row:\n{screen}");
    assert!(!screen.contains("fix the parser"), "{screen}");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ResumeFile(
            "/agent/sessions/--work-proj--/2026-11-20T10-00-00-000Z_bb22-middle.jsonl".into()
        ))
    );
}

#[test]
fn escape_clears_the_filter_and_then_closes() {
    let mut app = app_with(fixture());
    run_line(&mut app, "/resume");
    app.handle_ui(UiRequest::SetResume(Box::new(resume_data())), Instant::now());
    for c in "docs".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    assert!(
        !screen_text(&mut app).contains("fix the parser"),
        "the list is filtered"
    );
    // The keys may also ask the host for the highlighted row's preview (no host answers here); only the panel is checked.
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay_open(), "the first esc only clears the filter");
    let screen = screen_text(&mut app);
    assert!(
        screen.contains("fix the parser"),
        "every session is listed again:\n{screen}"
    );
    assert!(!screen.contains("⌕ docs"), "{screen}");
    press(&mut app, KeyCode::Esc);
    assert!(!app.overlay_open());
}

#[test]
fn the_new_session_names_are_in_the_completion_list() {
    for name in ["new", "resume", "tree", "compact"] {
        let mut app = app_with(fixture());
        for c in format!("/{name}").chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let screen = screen_text(&mut app);
        assert!(screen.contains(&format!("→ {name}")), "{name}\n{screen}");
    }
}

#[test]
fn a_replaced_transcript_shows_only_the_new_events() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_agent(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::User(UserMessage::new("old words"))),
        },
        now,
    );
    assert!(screen_text(&mut app).contains("old words"));
    app.handle_ui(
        UiRequest::ReplaceTranscript(vec![AgentEvent::MessageEnd {
            message: Box::new(Message::User(UserMessage::new("fresh words"))),
        }]),
        now,
    );
    let screen = screen_text(&mut app);
    assert!(screen.contains("fresh words"), "{screen}");
    assert!(!screen.contains("old words"), "{screen}");
    app.handle_ui(UiRequest::ReplaceTranscript(Vec::new()), now);
    assert!(
        !screen_text(&mut app).contains("fresh words"),
        "an empty replacement clears the transcript"
    );
}

#[test]
fn a_prefilled_editor_keeps_what_was_typed_since() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_ui(UiRequest::PrefillEditor("again".into()), now);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::Prompt("again".into()))
    );

    let mut app = App::new(Theme::default());
    press(&mut app, KeyCode::Char('x'));
    app.handle_ui(UiRequest::PrefillEditor("again".into()), now);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::Prompt("again\n\nx".into())),
        "the text the engine gives back was dropped when something was typed since"
    );
}
