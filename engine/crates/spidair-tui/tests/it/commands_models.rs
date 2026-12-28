//! `/model`, `/thinking`, `/swarm`, `/leads` and `/usage` driven through the app's table: the host's data comes in as
//! `UiRequest::SetCommandData`, the typed line runs the command, and the answer is a notice, a sent command or a pick.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::commands::{CommandData, ModelInfo, SwarmMode};
use spidair_types::ThinkingLevel;

const NONE: KeyModifiers = KeyModifiers::NONE;

fn info(provider: &str, id: &str) -> ModelInfo {
    ModelInfo {
        provider: provider.into(),
        id: id.into(),
        label: format!("{id} name"),
        ..ModelInfo::default()
    }
}

/// Three models (the bare id `gpt-5` is on two providers), the first one in use, thinking `medium` of
/// `off`, `low`, `medium`, `high`, and Simple swarm mode.
fn fixture() -> CommandData {
    CommandData {
        models: vec![
            info("anthropic", "claude-sonnet-4"),
            info("openai", "gpt-5"),
            info("llama-swap", "gpt-5"),
        ],
        cycle_models: vec![
            info("anthropic", "claude-sonnet-4"),
            info("openai", "gpt-5"),
            info("llama-swap", "gpt-5"),
        ],
        current_model: Some(info("anthropic", "claude-sonnet-4")),
        settings: Vec::new(),
        provider_errors: Vec::new(),
        model_sources: Vec::new(),
        favorites: Vec::new(),
        thinking: Some("medium".into()),
        thinking_levels: vec![
            ThinkingLevel::Off,
            ThinkingLevel::Low,
            ThinkingLevel::Medium,
            ThinkingLevel::High,
        ],
        leads_mode: false,
        login_signed_in: Vec::new(),
        login_external: Vec::new(),
    }
}

/// An app that has been given `data` as the host's command data.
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
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..40)
        .flat_map(|y| (0..120).map(move |x| (x, y)))
        .map(|(x, y)| buf[(x, y)].symbol().to_owned())
        .collect()
}

#[test]
fn model_without_argument_opens_the_panel_and_the_choice_switches() {
    let mut app = app_with(fixture());
    assert_eq!(run_line(&mut app, "/model"), None);
    assert!(app.overlay_open(), "the model panel is open");
    // The providers are anthropic, llama-swap, openai: down once to llama-swap, right into its models, then Enter.
    press(&mut app, KeyCode::Down);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        None,
        "enter on the provider moves into its models"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::SetModel {
            provider: "llama-swap".into(),
            model_id: "gpt-5".into(),
        })
    );
    assert!(!app.overlay_open());
}

#[test]
fn model_cancelled_panel_switches_nothing() {
    let mut app = app_with(fixture());
    run_line(&mut app, "/model");
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(!app.overlay_open());
}

#[test]
fn model_with_an_exact_reference_switches_at_once() {
    let mut app = app_with(fixture());
    assert_eq!(
        run_line(&mut app, "/model openai/gpt-5"),
        Some(AppCommand::SetModel {
            provider: "openai".into(),
            model_id: "gpt-5".into(),
        })
    );
    assert!(!app.overlay_open());
}

#[test]
fn model_with_a_bare_id_on_two_providers_opens_the_panel_filtered_by_it() {
    let mut app = app_with(fixture());
    assert_eq!(run_line(&mut app, "/model gpt-5"), None);
    assert!(app.overlay_open());
    assert!(screen_text(&mut app).contains("filter: gpt-5"));
    // Only the two gpt-5 models are listed; the first is llama-swap's.
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::SetModel {
            provider: "llama-swap".into(),
            model_id: "gpt-5".into(),
        })
    );
}

#[test]
fn model_with_a_partial_filter_opens_the_panel_filtered() {
    let mut app = app_with(fixture());
    assert_eq!(run_line(&mut app, "/model sonnet"), None);
    assert!(app.overlay_open());
    let screen = screen_text(&mut app);
    assert!(screen.contains("filter: sonnet"), "the panel holds the typed filter");
    assert!(
        !screen.contains("llama-swap"),
        "a provider without a match is not listed"
    );
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::SetModel {
            provider: "anthropic".into(),
            model_id: "claude-sonnet-4".into(),
        })
    );
}

#[test]
fn model_with_no_match_opens_the_panel_with_no_matches() {
    let mut app = app_with(fixture());
    assert_eq!(run_line(&mut app, "/model nothing-like-it"), None);
    assert!(app.overlay_open());
    assert!(screen_text(&mut app).contains("no matches"), "the panel says so");
}

#[test]
fn model_without_any_credentialed_model_says_so() {
    let mut app = app_with(CommandData::default());
    assert_eq!(run_line(&mut app, "/model"), None);
    assert!(screen_text(&mut app).contains("No models available"));
}

#[test]
fn thinking_with_a_level_sets_it_in_any_case() {
    let mut app = app_with(fixture());
    assert_eq!(
        run_line(&mut app, "/thinking HIGH"),
        Some(AppCommand::SetThinking(ThinkingLevel::High))
    );
}

#[test]
fn thinking_with_an_unsupported_level_lists_the_available_ones() {
    let mut app = app_with(fixture());
    assert_eq!(run_line(&mut app, "/thinking xhigh"), None);
    assert!(
        screen_text(&mut app).contains("Available levels: off, low, medium, high."),
        "the error lists the model's levels"
    );
}

#[test]
fn thinking_without_argument_picks_the_levels_of_the_model() {
    let mut app = app_with(fixture());
    assert_eq!(run_line(&mut app, "/thinking"), None);
    assert_eq!(app.dialogs(), 1);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::SetThinking(ThinkingLevel::Medium)),
        "the third level, medium, is the one in use"
    );
}

fn shift_tab(app: &mut App) -> Option<AppCommand> {
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
        Instant::now(),
    )
}

#[test]
fn shift_tab_cycles_the_thinking_level_and_wraps_after_the_highest() {
    let mut app = app_with(fixture());
    assert_eq!(shift_tab(&mut app), Some(AppCommand::SetThinking(ThinkingLevel::High)));
    assert!(screen_text(&mut app).contains("Thinking level: high"));
    assert_eq!(
        shift_tab(&mut app),
        Some(AppCommand::SetThinking(ThinkingLevel::Off)),
        "after the highest level comes the lowest, as in Pi"
    );
    assert_eq!(shift_tab(&mut app), Some(AppCommand::SetThinking(ThinkingLevel::Low)));
}

#[test]
fn shift_tab_on_a_model_without_thinking_says_so() {
    let mut app = app_with(CommandData {
        thinking_levels: vec![ThinkingLevel::Off],
        ..fixture()
    });
    assert_eq!(shift_tab(&mut app), None);
    assert!(screen_text(&mut app).contains("Current model does not support thinking"));
}

#[test]
fn swarm_with_a_word_sets_the_mode_and_leads_is_the_same_command() {
    let mut app = app_with(fixture());
    assert_eq!(
        run_line(&mut app, "/swarm leads"),
        Some(AppCommand::SetSwarm(SwarmMode::Leads))
    );
    assert_eq!(
        run_line(&mut app, "/leads simple"),
        Some(AppCommand::SetSwarm(SwarmMode::Simple))
    );
    assert_eq!(
        run_line(&mut app, "/leads on"),
        Some(AppCommand::SetSwarm(SwarmMode::Leads))
    );
}

#[test]
fn swarm_without_argument_picks_simple_or_leads() {
    let mut app = app_with(fixture());
    assert_eq!(run_line(&mut app, "/swarm"), None);
    assert_eq!(app.dialogs(), 1);
    press(&mut app, KeyCode::Down);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::SetSwarm(SwarmMode::Leads))
    );
}

#[test]
fn leads_without_argument_opens_the_same_picker() {
    let mut app = app_with(CommandData {
        leads_mode: true,
        ..fixture()
    });
    assert_eq!(run_line(&mut app, "/leads"), None);
    assert_eq!(app.dialogs(), 1);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::SetSwarm(SwarmMode::Simple)),
        "the first item is Simple, whatever the current mode"
    );
}

#[test]
fn swarm_unknown_word_is_a_notice() {
    let mut app = app_with(fixture());
    assert_eq!(run_line(&mut app, "/swarm wide"), None);
    assert!(screen_text(&mut app).contains("Unknown swarm mode"));
}

#[test]
fn usage_asks_the_host_for_the_report() {
    let mut app = app_with(fixture());
    assert_eq!(run_line(&mut app, "/usage"), Some(AppCommand::Usage));
}

#[test]
fn the_new_names_are_in_the_completion_list() {
    // The list shows five rows at a time, so each name is found by filtering on it.
    for name in ["model", "thinking", "swarm", "leads"] {
        let mut app = app_with(fixture());
        for c in format!("/{name}").chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let screen = screen_text(&mut app);
        // The arrow marks the list's highlighted row: the typed `/name` in the editor has none.
        assert!(screen.contains(&format!("→ {name}")), "{name} is listed");
    }
}
