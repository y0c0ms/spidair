//! `/fork`, `/clone`, `/rename`, `/reload`, `/session`, `/login` and `/logout` through the app's table: the typed line
//! sends the host its command, a bad argument gets a usage notice, and each row is listed with its summary.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::commands::{CommandData, CommandOutcome, TABLE};

const NONE: KeyModifiers = KeyModifiers::NONE;

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, NONE)), Instant::now())
}

/// Types `line` and presses Enter; the sent command, if any, is returned.
fn run_line(app: &mut App, line: &str) -> Option<AppCommand> {
    for c in line.chars() {
        assert_eq!(press(app, KeyCode::Char(c)), None, "typing {c}");
    }
    press(app, KeyCode::Enter)
}

/// The text of the screen (80 x 12), rows joined.
fn screen_text(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(80, 12)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..12)
        .flat_map(|y| (0..80).map(move |x| (x, y)))
        .map(|(x, y)| buf[(x, y)].symbol().to_owned())
        .collect()
}

#[test]
fn each_session_command_sends_its_host_command() {
    let cases = [
        ("/fork", AppCommand::Fork),
        ("/clone", AppCommand::Clone),
        ("/rename", AppCommand::Name(String::new())),
        ("/rename refactor auth", AppCommand::Name("refactor auth".into())),
        ("/session", AppCommand::SessionInfo),
        ("/reload", AppCommand::Reload),
        ("/login anthropic", AppCommand::Login("anthropic".into())),
        ("/logout", AppCommand::Logout(String::new())),
        ("/logout openai", AppCommand::Logout("openai".into())),
    ];
    for (line, expected) in cases {
        let mut app = App::new(Theme::default());
        assert_eq!(run_line(&mut app, line), Some(expected), "{line}");
        assert!(!app.should_quit());
    }
}

#[test]
fn login_and_logout_take_one_provider_name() {
    for line in ["/login a b", "/logout a b"] {
        let mut app = App::new(Theme::default());
        assert_eq!(run_line(&mut app, line), None, "{line} sends nothing");
        let screen = screen_text(&mut app);
        let usage = line.split(' ').next().unwrap().trim_start_matches('/');
        assert!(screen.contains(&format!("Usage: /{usage} [provider]")), "{screen}");
    }
}

#[test]
fn the_session_commands_have_their_rows_and_summaries() {
    let rows = [
        ("fork", "Create a new fork from a previous user message", None),
        ("clone", "Duplicate the current session at the current position", None),
        ("rename", "Set session display name", None),
        ("session", "Show session info and stats", None),
        (
            "reload",
            "Reload keybindings, extensions, skills, prompts, themes, and context files",
            None,
        ),
        ("login", "Configure provider authentication", Some("[provider]")),
        ("logout", "Remove provider authentication", Some("[provider]")),
    ];
    for (name, description, hint) in rows {
        let row = TABLE
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("/{name} has no row"));
        assert_eq!(row.description, description);
        assert_eq!(row.argument_hint, hint, "/{name}");
        assert!(row.summary().starts_with(hint.unwrap_or(description)), "/{name}");
    }
}

#[test]
fn the_session_commands_are_offered_in_the_completion_list() {
    // The list is filtered by what is typed: each name is found under its prefix.
    for (typed, name, summary) in [
        ("/fork", "fork", "Create a new fork"),
        ("/cl", "clone", "Duplicate the current session"),
        ("/ren", "rename", "Set session display name"),
        ("/se", "session", "Show session info and stats"),
        ("/log", "logout", "Remove provider authentication"),
        ("/rel", "reload", "Reload keybindings"),
    ] {
        let mut app = App::new(Theme::default());
        app.handle_ui(UiRequest::SetCommandData(Box::default()), Instant::now());
        for c in typed.chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let screen = screen_text(&mut app);
        // The summary is only in the list: the typed text holds the name already.
        assert!(screen.contains(summary), "/{name} is not listed for {typed}: {screen}");
    }
}

#[test]
fn name_without_an_argument_is_the_host_query() {
    // Pi shows the current name for a bare `/rename`; the host answers, so the app sends the command with no text.
    let outcome = (TABLE.iter().find(|c| c.name == "rename").unwrap().run)("", &CommandData::default());
    assert_eq!(outcome, CommandOutcome::Send(AppCommand::Name(String::new())));
}
