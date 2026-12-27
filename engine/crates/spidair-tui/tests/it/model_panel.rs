//! The `/model` panel over the chat (Node's `panels.ts` openModels with `pane.ts` and `catalog.ts`): its frame at 120x40
//! and 80x24 (snapshots, a fixture of two providers), and the keys: the two panes, the filter, Enter switches and
//! closes, Esc closes with no command, Ctrl+D (and Alt+D) flips the highlighted model's subagent capability without
//! closing, and Ctrl+R asks the host for a refresh. The subagent mark is the operator's opt-in: `[sub]` on a marked
//! model, nothing on any other (only a marked model may run a subagent).

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::commands::{CommandData, ModelInfo, ModelRefresh};
use spidair_tui::{Theme, Token};

/// Two providers: anthropic (`claude-sonnet-4` in use) and openai. Windows, output limits, capabilities and prices are
/// the catalog's shapes: a window in k or M, a price with and without decimals.
fn model(provider: &str, id: &str, window: u64, reasoning: bool, vision: bool, prices: (u64, u64)) -> ModelInfo {
    ModelInfo {
        provider: provider.into(),
        id: id.into(),
        label: format!("{id} name"),
        context_window: window,
        max_output: window / 4,
        reasoning,
        vision,
        input_price: prices.0,
        output_price: prices.1,
        external: false,
        subagent: None,
        stale: false,
    }
}

fn two_providers(favorites: &[&str]) -> CommandData {
    let sonnet = model(
        "anthropic",
        "claude-sonnet-4",
        1_000_000,
        true,
        true,
        (3_000_000, 15_000_000),
    );
    CommandData {
        models: vec![
            model(
                "anthropic",
                "claude-opus-4",
                200_000,
                true,
                true,
                (15_000_000, 75_000_000),
            ),
            sonnet.clone(),
            model("openai", "gpt-4o", 128_000, false, true, (2_500_000, 10_000_000)),
            model("openai", "gpt-5", 400_000, true, true, (1_250_000, 10_000_000)),
        ],
        current_model: Some(sonnet),
        favorites: favorites.iter().map(|f| (*f).to_owned()).collect(),
        ..CommandData::default()
    }
}

/// `data` with every model marked `[sub]`, as an operator who chose them for subagents has them.
fn marked(mut data: CommandData) -> CommandData {
    for m in &mut data.models {
        m.subagent = Some(true);
    }
    data
}

fn app_with(data: CommandData) -> App {
    let mut app = App::new(Theme::default());
    app.handle_ui(UiRequest::SetCommandData(Box::new(data)), Instant::now());
    app
}

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    key(app, code, KeyModifiers::NONE)
}

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now())
}

/// Types `line` (the panel takes each key), then Enter.
fn run_line(app: &mut App, line: &str) -> Option<AppCommand> {
    for c in line.chars() {
        assert_eq!(press(app, KeyCode::Char(c)), None, "typing {c}");
    }
    press(app, KeyCode::Enter)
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

fn set_model(provider: &str, id: &str) -> AppCommand {
    AppCommand::SetModel {
        provider: provider.into(),
        model_id: id.into(),
    }
}

// The footer of the fixture's models: none is marked `[sub]`, so subagents may not run on them.
const OPUS_FOOTER: &str = "claude-opus-4 · sub: off · 200k ctx · 50k out · reasoning · vision · $15/$75 per 1M";
const GPT_4O_FOOTER: &str = "gpt-4o · sub: off · 128k ctx · 32k out · vision · $2.5/$10 per 1M";
const GPT_5_FOOTER: &str = "gpt-5 · sub: off · 400k ctx · 100k out · reasoning · vision · $1.25/$10 per 1M";

#[test]
fn opens_on_the_first_provider_with_its_first_model_described() {
    let mut app = app_with(two_providers(&[]));
    assert_eq!(run_line(&mut app, "/model"), None);
    assert!(app.overlay_open());
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("Models"), "{text}");
    assert!(text.contains("alt+s star"), "the hint is the panel's");
    assert!(
        text.contains("anthropic") && text.contains("openai"),
        "both providers listed"
    );
    assert!(
        text.contains(OPUS_FOOTER),
        "the footer describes the highlighted model: {text}"
    );
}

#[test]
fn down_and_right_move_between_the_two_panes() {
    let mut app = app_with(two_providers(&[]));
    run_line(&mut app, "/model");
    press(&mut app, KeyCode::Down);
    assert!(
        screen(&mut app, 120, 40).contains(GPT_4O_FOOTER),
        "down on the left moves to openai"
    );
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Down);
    assert!(
        screen(&mut app, 120, 40).contains(GPT_5_FOOTER),
        "right then down moves the model"
    );
    press(&mut app, KeyCode::Down);
    assert!(screen(&mut app, 120, 40).contains(GPT_5_FOOTER), "the last model stays");
    press(&mut app, KeyCode::Up);
    assert!(screen(&mut app, 120, 40).contains(GPT_4O_FOOTER));
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Down);
    assert!(
        screen(&mut app, 120, 40).contains(GPT_4O_FOOTER),
        "from the left pane, down moves the provider and the model goes back to the first"
    );
    // Leave the second model highlighted, then change the provider: the next one starts on its first model.
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Up);
    assert!(
        screen(&mut app, 120, 40).contains(OPUS_FOOTER),
        "up on the left goes to anthropic's first model"
    );
}

#[test]
fn typing_filters_both_panes_and_the_title_shows_the_filter() {
    let mut app = app_with(two_providers(&[]));
    run_line(&mut app, "/model");
    for c in "gpt-4".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("filter: gpt-4"), "{text}");
    assert!(text.contains("gpt-4o"));
    assert!(
        !text.contains("claude-opus-4"),
        "the filter hides the other provider's models"
    );
    for _ in 0.."gpt-4".len() {
        press(&mut app, KeyCode::Backspace);
    }
    assert!(
        screen(&mut app, 120, 40).contains("claude-opus-4"),
        "backspace clears it"
    );
}

#[test]
fn a_provider_name_filter_shows_that_provider_with_all_its_models() {
    let mut app = app_with(two_providers(&[]));
    run_line(&mut app, "/model");
    for c in "anthropic".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("claude-opus-4") && text.contains("claude-sonnet-4"));
    assert!(!text.contains("gpt-5"));
}

#[test]
fn enter_on_the_highlighted_model_switches_to_it_and_closes() {
    let mut app = app_with(two_providers(&[]));
    run_line(&mut app, "/model");
    press(&mut app, KeyCode::Down);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        None,
        "enter on the left opens the models"
    );
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Enter), Some(set_model("openai", "gpt-5")));
    assert!(!app.overlay_open(), "the panel closes");
    assert_eq!(app.dialogs(), 0);
}

#[test]
fn enter_after_a_filter_switches_to_the_filtered_model() {
    let mut app = app_with(two_providers(&[]));
    run_line(&mut app, "/model");
    for c in "gpt-4".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(press(&mut app, KeyCode::Enter), Some(set_model("openai", "gpt-4o")));
    assert!(!app.overlay_open());
}

#[test]
fn escape_closes_without_a_command() {
    let mut app = app_with(two_providers(&[]));
    run_line(&mut app, "/model");
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(!app.overlay_open());
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        None,
        "the editor has the next key again"
    );
}

/// Ctrl+D puts the highlighted model's `[sub]` mark on or takes it off instead of leaving the panel: the mark follows at
/// once, the panel stays open on the same model, and the host is told once where to save it (Alt+D, for terminals that
/// keep Ctrl+D, sends the same command). An unmarked model shows nothing, never `no sub`.
#[test]
fn ctrl_d_flips_the_capability_and_ctrl_r_asks_for_a_refresh() {
    for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
        let mut app = app_with(two_providers(&[]));
        run_line(&mut app, "/model");
        assert!(
            !screen(&mut app, 120, 40).contains("[sub]"),
            "a fresh config marks no row"
        );
        // The first group is anthropic and the panel starts in the left pane: Right, then the first row.
        press(&mut app, KeyCode::Right);
        assert_eq!(
            key(&mut app, KeyCode::Char('d'), modifiers),
            Some(AppCommand::SetSubagentCapability {
                provider: "anthropic".into(),
                model_id: "claude-opus-4".into(),
                subagent: true,
            }),
            "one command per key press ({modifiers:?})"
        );
        assert!(app.overlay_open(), "the panel stays open");
        let text = screen(&mut app, 120, 40);
        assert!(text.contains("claude-opus-4 [sub]"), "the mark is on: {text}");
        assert!(
            !text.contains("claude-sonnet-4 [sub]"),
            "the other models keep no mark: {text}"
        );
        // The same key takes the mark off again: the row shows nothing, not `no sub`.
        assert_eq!(
            key(&mut app, KeyCode::Char('d'), modifiers),
            Some(AppCommand::SetSubagentCapability {
                provider: "anthropic".into(),
                model_id: "claude-opus-4".into(),
                subagent: false,
            })
        );
        let text = screen(&mut app, 120, 40);
        assert!(
            !text.contains("claude-opus-4 [sub]") && !text.contains("no sub"),
            "{text}"
        );
    }
    let mut app = app_with(two_providers(&[]));
    run_line(&mut app, "/model");
    assert_eq!(
        key(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL),
        Some(AppCommand::RefreshModels)
    );
    assert!(app.overlay_open(), "the panel stays for the refresh too");
}

/// The subagent list follows a toggle at once: a model that stops being capable leaves that list (and is counted as
/// hidden) on the same key press, without a refresh.
#[test]
fn the_subagent_list_follows_a_toggle_at_once() {
    let mut app = app_with(marked(two_providers(&[])));
    run_line(&mut app, "/model --subagent");
    // The subagent list holds anthropic's two models and openai's two; the cursor starts on the first group's first row.
    press(&mut app, KeyCode::Right);
    assert_eq!(
        key(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL),
        Some(AppCommand::SetSubagentCapability {
            provider: "anthropic".into(),
            model_id: "claude-opus-4".into(),
            subagent: false,
        })
    );
    let text = screen(&mut app, 120, 24);
    assert!(!text.contains("claude-opus-4"), "it left the subagent list: {text}");
    assert!(
        text.contains("1 hidden (not subagent-capable)"),
        "the count followed: {text}"
    );
    assert!(app.overlay_open());
}

#[test]
fn the_panel_is_drawn_at_120_by_40() {
    let mut app = app_with(two_providers(&["openai/gpt-5"]));
    run_line(&mut app, "/model");
    assert_snapshot!(screen(&mut app, 120, 40));
}

#[test]
fn the_panel_is_drawn_at_80_by_24() {
    let mut app = app_with(two_providers(&["openai/gpt-5"]));
    run_line(&mut app, "/model");
    assert_snapshot!(screen(&mut app, 80, 24));
}

/// `/model --subagent`: the same two panes, only the subagent-capable models, and the ones left out counted under the
/// list so they are visibly gone rather than silently missing.
#[test]
fn the_subagent_list_leaves_the_incapable_models_out() {
    let mut data = marked(two_providers(&["openai/gpt-5"]));
    data.models[2].subagent = None; // openai/gpt-4o is not marked
    let mut app = app_with(data);
    run_line(&mut app, "/model --subagent");
    assert_snapshot!(screen(&mut app, 120, 24));
}

/// Ctrl+R re-reads the sources: the panel says `refreshing…` at once (the host works off the UI thread), then takes
/// the answer — the same model still highlighted although the list moved — and names the source that failed.
#[test]
fn ctrl_r_shows_refreshing_then_the_new_list_and_a_failed_source() {
    let mut app = app_with(two_providers(&["openai/gpt-5"]));
    run_line(&mut app, "/model");
    assert_eq!(
        key(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL),
        Some(AppCommand::RefreshModels),
        "the panel asks the host, it does not fetch itself"
    );
    assert_snapshot!("refreshing", screen(&mut app, 120, 40));

    // The gateway answered: gpt-4o is gone from the account, and openai refused the next call.
    let refresh = ModelRefresh {
        generation: 1,
        models: vec![
            model(
                "anthropic",
                "claude-sonnet-4",
                1_000_000,
                true,
                true,
                (3_000_000, 15_000_000),
            ),
            model(
                "anthropic",
                "claude-opus-4",
                200_000,
                true,
                true,
                (15_000_000, 75_000_000),
            ),
            model("openai", "gpt-5", 400_000, true, true, (1_250_000, 10_000_000)),
        ],
        errors: vec!["openai: 401".into()],
        sources: vec!["models.dev: fetched now (opencode-go 45, opencode 146)".into()],
    };
    app.handle_ui(UiRequest::ModelsRefreshed(Box::new(refresh)), Instant::now());
    let text = screen(&mut app, 120, 40);
    assert!(!text.contains("refreshing…"), "the marker is gone");
    assert!(text.contains("openai: 401"), "the failed source is named: {text}");
    assert!(
        text.contains("gpt-5 · ★ favorite · sub: off · 400k ctx · 100k out · reasoning · vision"),
        "the cursor stayed on gpt-5 (the price tail is cut by the panel's width): {text}"
    );
    assert!(!text.contains("gpt-4o"), "the model the gateway dropped is gone");
    assert_snapshot!("failed_source", text);

    // A new model sorts before the highlighted one: the highlight follows the model, not its row number.
    let mut app = app_with(two_providers(&[]));
    run_line(&mut app, "/model");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
    let mut models = two_providers(&[]).models;
    models.push(model(
        "anthropic",
        "claude-haiku-4",
        200_000,
        true,
        true,
        (1_000_000, 5_000_000),
    ));
    let refresh = ModelRefresh {
        generation: 1,
        models,
        errors: Vec::new(),
        sources: Vec::new(),
    };
    app.handle_ui(UiRequest::ModelsRefreshed(Box::new(refresh)), Instant::now());
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("claude-haiku-4"), "the new list is shown: {text}");
    assert!(
        text.contains("claude-sonnet-4 · sub: off · "),
        "the cursor stayed on claude-sonnet-4: {text}"
    );
}

/// A model models.dev no longer lists is marked `[stale]` in the row (kept, never deleted), and the line under the
/// list says which source answered — so "nothing is new" reads differently from "the fetch failed".
#[test]
fn a_stale_model_is_marked_and_the_source_line_says_who_answered() {
    let mut dropped = model("opencode-go", "hy4-flash-free", 1_000_000, true, true, (0, 0));
    dropped.stale = true;
    let data = CommandData {
        models: vec![
            model("opencode-go", "glm-5.2", 1_000_000, true, false, (1_400_000, 4_400_000)),
            dropped,
        ],
        model_sources: vec!["models.dev: fetched now (opencode 146, opencode-go 45) · 1 stale".into()],
        ..CommandData::default()
    };
    let mut app = app_with(data);
    run_line(&mut app, "/model");
    let text = screen(&mut app, 120, 40);
    assert!(
        !text.contains("glm-5.2 [sub]"),
        "a model nothing was said about is unmarked: {text}"
    );
    assert!(
        text.contains("hy4-flash-free [stale]"),
        "the dropped model is marked stale, not removed: {text}"
    );
    assert!(
        text.contains("models.dev: fetched now (opencode 146, opencode-go 45) · 1 stale"),
        "the source line explains the marks: {text}"
    );
}

/// A failed source is one line under the list, next to the source line that says what the catalog is: the operator can
/// tell an unchanged catalog from one that could not be read.
#[test]
fn a_failed_source_and_the_catalog_only_line_are_both_shown() {
    let data = CommandData {
        models: vec![model("openai", "gpt-5", 400_000, true, true, (1_250_000, 10_000_000))],
        provider_errors: vec!["models.dev: offline".into()],
        model_sources: vec!["models.dev: catalog only (no cache)".into()],
        ..CommandData::default()
    };
    let mut app = app_with(data);
    run_line(&mut app, "/model");
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("models.dev: offline"), "{text}");
    assert!(text.contains("models.dev: catalog only (no cache)"), "{text}");
}

#[test]
fn an_external_provider_s_models_are_marked_external() {
    let mut echo = model("fake", "echo", 32_000, false, false, (0, 0));
    echo.external = true;
    let data = CommandData {
        models: vec![
            echo,
            model("openai", "gpt-5", 400_000, true, true, (1_250_000, 10_000_000)),
        ],
        ..CommandData::default()
    };
    let mut app = app_with(data);
    run_line(&mut app, "/model");
    assert_snapshot!(screen(&mut app, 120, 24));
}

/// Two refreshes answer in reverse order (the start's own fill and a Ctrl+R work on tasks of their own): the answer
/// the older read produced is dropped, in the open panel and in the data the next `/model` builds its list from.
#[test]
fn an_older_refresh_answer_is_dropped() {
    let mut app = app_with(two_providers(&["openai/gpt-5"]));
    run_line(&mut app, "/model");
    let newer = ModelRefresh {
        generation: 2,
        models: vec![model(
            "openai",
            "gpt-5-turbo",
            400_000,
            true,
            true,
            (1_250_000, 10_000_000),
        )],
        errors: Vec::new(),
        sources: vec!["models.dev: fetched now (opencode 146, opencode-go 45)".into()],
    };
    let older = ModelRefresh {
        generation: 1,
        models: vec![model(
            "openai",
            "gpt-4o-legacy",
            128_000,
            false,
            true,
            (2_500_000, 10_000_000),
        )],
        errors: Vec::new(),
        sources: Vec::new(),
    };
    let now = Instant::now();
    app.handle_ui(UiRequest::ModelsRefreshed(Box::new(newer)), now);
    app.handle_ui(UiRequest::ModelsRefreshed(Box::new(older)), now);
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("gpt-5-turbo"), "the newer read's list is shown: {text}");
    assert!(!text.contains("gpt-4o-legacy"), "the older answer was dropped: {text}");

    // The commands data is the list the next `/model` shows: it kept the newer read too.
    assert_eq!(press(&mut app, KeyCode::Esc), None, "Esc closes the panel");
    assert!(!app.overlay_open());
    run_line(&mut app, "/model");
    let again = screen(&mut app, 120, 40);
    assert!(
        again.contains("gpt-5-turbo"),
        "the next /model shows the newer list: {again}"
    );
    assert!(!again.contains("gpt-4o-legacy"));
}

/// The status lines have rows of their own: the last model of a long list and the box stay whole under them.
#[test]
fn the_status_lines_cover_no_row_of_a_long_list() {
    let mut data = two_providers(&[]);
    data.models = (0..30)
        .map(|i| model("openai", &format!("model-{i:02}"), 1_000, false, false, (0, 0)))
        .collect();
    data.current_model = None;
    let mut app = app_with(data.clone());
    run_line(&mut app, "/model");
    key(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
    let refresh = ModelRefresh {
        generation: 1,
        models: data.models,
        errors: vec!["openai: 401".into()],
        sources: vec!["models.dev: fetched now".into()],
    };
    app.handle_ui(UiRequest::ModelsRefreshed(Box::new(refresh)), Instant::now());
    press(&mut app, KeyCode::Right);
    for _ in 0..40 {
        press(&mut app, KeyCode::Down);
    }
    let shown = screen(&mut app, 80, 24);
    for part in ["model-29", "models.dev: fetched now", "openai: 401", "╰"] {
        assert!(shown.contains(part), "{part}:\n{shown}");
    }
    let last = shown.lines().position(|line| line.contains("model-29")).unwrap();
    let status = shown.lines().position(|line| line.contains("openai: 401")).unwrap();
    assert!(status > last + 1, "the box's border is between them:\n{shown}");
}

#[test]
fn only_the_refreshing_line_of_the_status_is_in_the_accent() {
    let mut app = app_with(two_providers(&[]));
    run_line(&mut app, "/model");
    let colour = |app: &mut App, needle: &str| {
        let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let buf = term.backend().buffer();
        (0..40)
            .find_map(|y| {
                let row: String = (0..120).map(|x| buf[(x, y)].symbol()).collect();
                let at = row.find(needle)?;
                Some(buf[(u16::try_from(row[..at].chars().count()).unwrap(), y)].fg)
            })
            .expect(needle)
    };
    key(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
    let refreshing = colour(&mut app, "refreshing…");
    let refresh = ModelRefresh {
        generation: 1,
        models: two_providers(&[]).models,
        errors: vec!["openai: 401".into()],
        sources: Vec::new(),
    };
    app.handle_ui(UiRequest::ModelsRefreshed(Box::new(refresh)), Instant::now());
    let failed = colour(&mut app, "openai: 401");
    let theme = Theme::default();
    assert_eq!(refreshing, theme.color(Token::Accent));
    assert_eq!(failed, theme.color(Token::Muted));
}
