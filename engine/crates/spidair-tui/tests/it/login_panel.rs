//! `/login` as the two-pane overlay: bare `/login` opens it with the host's signed-in marker, its frame at 120x40 and
//! 80x24 (snapshots), and the keys: navigate both panes, Enter on a provider (and on llama-swap, whose setup the host
//! runs) sends its login and closes, Enter on an unsupported row shows why and stays open, Esc closes with no command.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::commands::CommandData;

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), Instant::now())
}

/// Types `line` and presses Enter; the sent command, if any, is returned.
fn run_line(app: &mut App, line: &str) -> Option<AppCommand> {
    for c in line.chars() {
        assert_eq!(press(app, KeyCode::Char(c)), None, "typing {c}");
    }
    press(app, KeyCode::Enter)
}

/// An app whose host reports `signed_in` as the signed-in `/login` entries.
fn app_with_signed_in(signed_in: &[&str]) -> App {
    let mut app = App::new(Theme::default());
    let data = CommandData {
        login_signed_in: signed_in.iter().map(|s| (*s).to_owned()).collect(),
        ..CommandData::default()
    };
    app.handle_ui(UiRequest::SetCommandData(Box::new(data)), Instant::now());
    app
}

/// An app whose host reports the external providers `names`.
fn app_with_external(names: &[&str]) -> App {
    let mut app = App::new(Theme::default());
    let data = CommandData {
        login_external: names.iter().map(|s| (*s).to_owned()).collect(),
        ..CommandData::default()
    };
    app.handle_ui(UiRequest::SetCommandData(Box::new(data)), Instant::now());
    app
}

/// The screen as text, trailing blanks trimmed.
fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let rows: Vec<String> = (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect();
    rows.join("\n")
}

#[test]
fn bare_login_opens_the_panel_and_sends_nothing() {
    let mut app = app_with_signed_in(&[]);
    assert_eq!(run_line(&mut app, "/login"), None);
    assert!(app.overlay_open(), "the panel is open");
}

#[test]
fn the_panel_marks_the_signed_in_entries() {
    let mut app = app_with_signed_in(&["OpenAI", "Anthropic"]);
    run_line(&mut app, "/login");
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("● OpenAI"), "{text}");
    assert!(text.contains("● Anthropic"), "{text}");
    assert!(text.contains("○ Gemini"), "{text}");
    assert!(text.contains("Log in"), "{text}");
    assert!(
        text.contains("↑↓ move · ←→ pane · enter choose · ctrl+x log out · esc close"),
        "{text}"
    );
}

#[test]
fn login_panel_120x40() {
    let mut app = app_with_signed_in(&["OpenAI"]);
    run_line(&mut app, "/login");
    assert_snapshot!(screen(&mut app, 120, 40));
}

#[test]
fn login_panel_80x24() {
    let mut app = app_with_signed_in(&["OpenAI"]);
    run_line(&mut app, "/login");
    assert_snapshot!(screen(&mut app, 80, 24));
}

#[test]
fn navigate_both_panes_then_enter_sends_the_provider_login_and_closes() {
    let mut app = app_with_signed_in(&[]);
    run_line(&mut app, "/login");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Up);
    // Back on the left pane, Down reaches the next provider; a dead Left would leave the keys on the rows.
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Right), None);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::Login("openai".into())),
        "the third provider, OpenAI"
    );
    assert!(!app.overlay_open(), "the panel closes");
}

#[test]
fn enter_on_the_group_list_moves_to_the_rows_first() {
    let mut app = app_with_signed_in(&[]);
    run_line(&mut app, "/login");
    // Enter on the left pane moves into the rows; it does not sign in yet.
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(app.overlay_open());
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::Login("anthropic".into()))
    );
}

#[test]
fn enter_on_devin_shows_its_note_and_the_panel_stays_open() {
    let mut app = app_with_signed_in(&[]);
    run_line(&mut app, "/login");
    for _ in 0..6 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Right);
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(app.overlay_open(), "the panel stays open");
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("Devin: Devin's public API is a sessions API"), "{text}");
}

#[test]
fn enter_on_llama_swap_runs_the_setup_the_host_serves_and_closes() {
    let mut app = app_with_signed_in(&[]);
    run_line(&mut app, "/login");
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Right);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::Login("llama-swap".into())),
        "the host's /login llama-swap runs the setup flow"
    );
    assert!(!app.overlay_open(), "the panel closes with the command");
}

#[test]
fn esc_closes_the_panel_with_no_command() {
    let mut app = app_with_signed_in(&[]);
    run_line(&mut app, "/login");
    press(&mut app, KeyCode::Right);
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(!app.overlay_open());
}

#[test]
fn ctrl_x_logs_the_highlighted_provider_out_through_the_host_and_stays_open() {
    let mut app = app_with_signed_in(&["OpenAI"]);
    run_line(&mut app, "/login");
    for _ in 0..2 {
        press(&mut app, KeyCode::Down);
    }
    let ctrl_x = Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    assert_eq!(
        app.handle_terminal(ctrl_x, Instant::now()),
        Some(AppCommand::Logout("openai".into()))
    );
    assert!(app.overlay_open(), "the panel stays open");
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("stored: OpenAI"), "{text}");
}

#[test]
fn an_external_provider_is_listed_after_the_base_entries_and_before_the_add_group() {
    let mut app = app_with_external(&["fake"]);
    run_line(&mut app, "/login");
    let text = screen(&mut app, 120, 40);
    let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("{needle} missing:\n{text}"));
    assert!(at("OpenRouter") < at("◇ fake"), "{text}");
    assert!(at("◇ fake") < at("+ Add another provider"), "{text}");
    for _ in 0..spidair_tui::overlay::login_list::BASE.len() {
        press(&mut app, KeyCode::Down);
    }
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("Sign in (external provider)"), "{text}");
    assert!(text.contains("external"), "{text}");
    assert!(text.contains("providers.d/fake"), "{text}");
}

#[test]
fn enter_on_an_external_provider_sends_its_login_and_closes() {
    let mut app = app_with_external(&["fake"]);
    run_line(&mut app, "/login");
    for _ in 0..spidair_tui::overlay::login_list::BASE.len() {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Right);
    assert_eq!(press(&mut app, KeyCode::Enter), Some(AppCommand::Login("fake".into())));
    assert!(!app.overlay_open(), "the panel closes");
}

#[test]
fn ctrl_x_on_an_external_provider_shows_a_notice_and_sends_nothing() {
    let mut app = app_with_external(&["fake"]);
    run_line(&mut app, "/login");
    for _ in 0..spidair_tui::overlay::login_list::BASE.len() {
        press(&mut app, KeyCode::Down);
    }
    let sent = app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
        Instant::now(),
    );
    assert_eq!(sent, None);
    assert!(app.overlay_open());
    let text = screen(&mut app, 120, 40);
    assert!(
        text.contains("fake keeps its own sign-in: log out in the provider"),
        "{text}"
    );
}

#[test]
fn without_external_providers_the_list_ends_with_the_add_group() {
    let mut app = app_with_external(&[]);
    run_line(&mut app, "/login");
    let text = screen(&mut app, 120, 40);
    assert!(!text.contains("◇"), "{text}");
    let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("{needle} missing:\n{text}"));
    assert!(at("Google Cloud Vertex AI") < at("+ Add another provider"), "{text}");
    assert!(!text.contains("Sign in (external provider)"), "{text}");
}

#[test]
fn the_google_rows_are_listed_with_their_help_and_marked_when_signed_in() {
    let mut app = app_with_signed_in(&["Google AI subscription (Antigravity)"]);
    run_line(&mut app, "/login");
    for _ in 0..spidair_tui::overlay::login_list::BASE.len() - 2 {
        press(&mut app, KeyCode::Down);
    }
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("● Google AI subscription"), "{text}");
    assert!(text.contains("○ Google Cloud Vertex AI"), "{text}");
    assert!(text.contains("Sign in with your account"), "{text}");
    press(&mut app, KeyCode::Down);
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("Check gcloud credentials"), "{text}");
    assert!(text.contains("Add projects with /import-providers"), "{text}");
}

#[test]
fn enter_on_a_google_row_sends_its_login_and_closes() {
    for (downs, provider) in [(9, "google-antigravity"), (10, "google-vertex")] {
        let mut app = app_with_signed_in(&[]);
        run_line(&mut app, "/login");
        for _ in 0..downs {
            press(&mut app, KeyCode::Down);
        }
        press(&mut app, KeyCode::Right);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(AppCommand::Login(provider.into()))
        );
        assert!(!app.overlay_open(), "the panel closes");
    }
}

#[test]
fn llama_swap_detected_lists_its_row_with_the_setup_and_the_help() {
    // The marker reads the saved URL: the engine offers llama-swap as a provider, with the setup the Node list shows.
    let mut app = app_with_signed_in(&["llama-swap (local)"]);
    run_line(&mut app, "/login");
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Right);
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("● llama-swap (local)"), "{text}");
    assert!(text.contains("Set up llama-swap"), "{text}");
    assert!(text.contains("signed in"), "{text}");
    assert_snapshot!("login_llama_swap_detected", text);
}

#[test]
fn llama_swap_not_set_up_says_not_set_and_the_same_help() {
    let mut app = app_with_signed_in(&[]);
    run_line(&mut app, "/login");
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Right);
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("○ llama-swap (local)"), "{text}");
    assert!(text.contains("Set up llama-swap"), "{text}");
    assert!(text.contains("not set"), "{text}");
    assert_snapshot!("login_llama_swap_not_set_up", text);
}

/// The open panel follows the host after a logout: the marks and the title are the logins of now.
#[test]
fn an_open_panel_takes_the_hosts_logins_of_now() {
    let mut app = app_with_signed_in(&["OpenAI"]);
    run_line(&mut app, "/login");
    assert!(screen(&mut app, 120, 40).contains("stored: OpenAI"));
    app.handle_ui(UiRequest::SetCommandData(Box::default()), Instant::now());
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("stored: none") && text.contains("○ OpenAI"), "{text}");
}
