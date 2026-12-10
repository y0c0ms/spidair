//! `/model` favourites through the app (Node's model panel: `alt+s fav`, the ★ on a row, `extensions/model-panels/pane.ts`
//! and `panels.ts`): Alt+S stars the highlighted model, the host gets `SetFavorite`, the panel stays open and regroups
//! with the Favourites group. Ctrl+P walks the models the host gives (the favourites, once the host scopes them).

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::commands::{CommandData, ModelInfo};

fn info(provider: &str, id: &str) -> ModelInfo {
    ModelInfo {
        provider: provider.into(),
        id: id.into(),
        label: format!("{id} name"),
        ..ModelInfo::default()
    }
}

/// The three models of the other tests, the first in use, and `favorites` starred.
fn fixture(favorites: &[&str]) -> CommandData {
    CommandData {
        models: vec![
            info("anthropic", "claude-sonnet-4"),
            info("openai", "gpt-5"),
            info("llama-swap", "gpt-5"),
        ],
        current_model: Some(info("anthropic", "claude-sonnet-4")),
        favorites: favorites.iter().map(|s| (*s).to_owned()).collect(),
        ..CommandData::default()
    }
}

fn app_with(data: CommandData) -> App {
    let mut app = App::new(Theme::default());
    app.handle_ui(UiRequest::SetCommandData(Box::new(data)), Instant::now());
    app
}

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now())
}

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    key(app, code, KeyModifiers::NONE)
}

fn alt_s(app: &mut App) -> Option<AppCommand> {
    key(app, KeyCode::Char('s'), KeyModifiers::ALT)
}

fn ctrl_p(app: &mut App) -> Option<AppCommand> {
    key(app, KeyCode::Char('p'), KeyModifiers::CONTROL)
}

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

fn set_favorite(provider: &str, model_id: &str, favorite: bool) -> AppCommand {
    AppCommand::SetFavorite {
        provider: provider.into(),
        model_id: model_id.into(),
        favorite,
    }
}

#[test]
fn alt_s_stars_the_highlighted_model_and_keeps_the_panel_open() {
    let mut app = app_with(fixture(&[]));
    assert_eq!(run_line(&mut app, "/model"), None);
    // Left pane: openai is the second group; Right moves into its rows, where gpt-5 is the first.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    assert_eq!(alt_s(&mut app), Some(set_favorite("openai", "gpt-5", true)));
    assert!(app.overlay_open(), "the panel stays open");
    let screen = screen_text(&mut app);
    assert!(screen.contains("Favourites"), "the Favourites group appears: {screen}");
    assert!(screen.contains("★ favorite"), "the footer says so");
    assert_eq!(
        alt_s(&mut app),
        Some(set_favorite("openai", "gpt-5", false)),
        "a second press unstars it"
    );
    assert!(app.overlay_open());
    assert!(
        !screen_text(&mut app).contains("Favourites"),
        "the group goes with the last star"
    );
}

#[test]
fn the_cursor_stays_on_the_starred_row_after_the_regroup() {
    let mut app = app_with(fixture(&[]));
    run_line(&mut app, "/model");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    alt_s(&mut app);
    // The Favourites group is inserted above the cursor's group; the cursor follows openai/gpt-5, so a second Alt+S
    // unstars that model.
    assert_eq!(alt_s(&mut app), Some(set_favorite("openai", "gpt-5", false)));
}

#[test]
fn starred_models_show_their_star_when_the_panel_opens_and_enter_still_switches() {
    let mut app = app_with(fixture(&["llama-swap/gpt-5"]));
    assert_eq!(run_line(&mut app, "/model"), None);
    // The Favourites group is first; its only row is llama-swap/gpt-5.
    let screen = screen_text(&mut app);
    assert!(screen.contains("★gpt-5"), "{screen}");
    press(&mut app, KeyCode::Right);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::SetModel {
            provider: "llama-swap".into(),
            model_id: "gpt-5".into(),
        })
    );
    assert!(!app.overlay_open(), "enter closes the panel");
}

#[test]
fn alt_s_does_nothing_outside_the_model_panel() {
    let mut app = app_with(fixture(&[]));
    assert_eq!(alt_s(&mut app), None, "no panel open");
    assert_eq!(run_line(&mut app, "/swarm"), None);
    assert_eq!(app.dialogs(), 1);
    assert_eq!(alt_s(&mut app), None, "a swarm pick has no favourites");
    assert_eq!(app.dialogs(), 1);
}

#[test]
fn ctrl_p_walks_the_models_the_host_gives_in_their_order_and_wraps() {
    // The host gives the favourites (its scope): Ctrl+P walks only these, in the order given.
    let favourites = CommandData {
        models: vec![info("openai", "gpt-5"), info("llama-swap", "gpt-5")],
        current_model: Some(info("openai", "gpt-5")),
        ..fixture(&[])
    };
    let mut app = app_with(favourites);
    assert_eq!(
        ctrl_p(&mut app),
        Some(AppCommand::SetModel {
            provider: "llama-swap".into(),
            model_id: "gpt-5".into(),
        })
    );
    app.handle_ui(
        UiRequest::SetCommandData(Box::new(CommandData {
            models: vec![info("openai", "gpt-5"), info("llama-swap", "gpt-5")],
            current_model: Some(info("llama-swap", "gpt-5")),
            ..fixture(&[])
        })),
        Instant::now(),
    );
    assert_eq!(
        ctrl_p(&mut app),
        Some(AppCommand::SetModel {
            provider: "openai".into(),
            model_id: "gpt-5".into(),
        }),
        "the last favourite wraps to the first"
    );
}

#[test]
fn ctrl_p_with_one_favourite_says_so() {
    let one = CommandData {
        models: vec![info("openai", "gpt-5")],
        current_model: Some(info("openai", "gpt-5")),
        ..fixture(&[])
    };
    let mut app = app_with(one);
    assert_eq!(ctrl_p(&mut app), None);
    assert!(screen_text(&mut app).contains("Only one model available"));
}
