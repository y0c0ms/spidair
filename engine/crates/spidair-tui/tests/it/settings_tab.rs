//! The Settings side tab: `/settings` opens it (the last side tab, expanded and focused), its two sections (Session and
//! Harness), a number typed and checked, Esc giving the keys back, and an extension's tab going before it. The saves a
//! key leaves for the host are in `src/app/settings_tests.rs`. The design is in `docs/engine/design/settings-tab.md`.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::{Value, json};
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::commands::CommandData;
use spidair_tui::panel::settings::PanelSettings;
use spidair_tui::panel::side::{RenderCtx, SideView, ViewIcon};
use spidair_tui::settings::{Button, RowKind, SaveKey, SessionKey, SettingRow, Tone};
use std::any::Any;
use std::time::Instant;

/// A harness row (saved in settings.json at `id`), with the value the host read.
fn harness(group: &str, id: &str, label: &str, kind: RowKind, value: Value) -> SettingRow {
    SettingRow {
        section: spidair_tui::settings::Section::Harness,
        owner: None,
        id: id.into(),
        group: group.into(),
        label: label.into(),
        kind,
        value,
        help: format!("About {label}."),
        warn: None,
        save: Some(SaveKey::Setting {
            path: id.split('.').map(str::to_owned).collect(),
        }),
    }
}

fn choice(list: &[&str]) -> RowKind {
    RowKind::Choice(list.iter().map(|item| (*item).to_owned()).collect())
}

/// The host's rows in the order the host sends them: the Session rows (the model, the thinking level, the cache lifetime and
/// the action bar), then the Harness rows (the theme and the glyph tier first, under View).
#[expect(
    clippy::too_many_lines,
    reason = "the host's rows, one literal each: longer than the lint's limit"
)]
fn sample_rows() -> Vec<SettingRow> {
    let session = |id: &str, group: &str, label: &str, kind: RowKind, value: Value, save: Option<SaveKey>| SettingRow {
        section: spidair_tui::settings::Section::Session,
        owner: None,
        id: id.into(),
        group: group.into(),
        label: label.into(),
        kind,
        value,
        help: format!("About {label}."),
        warn: None,
        save,
    };
    vec![
        session(
            "session.model",
            "Model",
            "Model",
            RowKind::Buttons(vec![Button {
                label: "Change…".into(),
                tone: Tone::Accent,
                command: "model".into(),
            }]),
            json!("anthropic/claude-opus-5-5"),
            None,
        ),
        session(
            "session.thinking",
            "Model",
            "Thinking level (this session)",
            choice(&["off", "low", "medium", "high"]),
            json!("medium"),
            Some(SaveKey::Session {
                key: SessionKey::Thinking,
            }),
        ),
        session(
            "session.cacheRetention",
            "Prompt cache",
            "Cache lifetime (this session)",
            choice(&["long", "short"]),
            json!("long"),
            Some(SaveKey::Session {
                key: SessionKey::CacheRetention,
            }),
        ),
        session(
            "session.actions",
            "",
            "",
            RowKind::Buttons(vec![
                Button {
                    label: "Restart".into(),
                    tone: Tone::Accent,
                    command: "restart".into(),
                },
                Button {
                    label: "Update · 0.2.9".into(),
                    tone: Tone::Ok,
                    command: "update".into(),
                },
            ]),
            Value::Null,
            None,
        ),
        SettingRow {
            save: Some(SaveKey::Setting {
                path: vec!["theme".into()],
            }),
            ..harness(
                "View",
                "theme",
                "Theme",
                choice(&["dark", "light", "high-contrast"]),
                json!("dark"),
            )
        },
        SettingRow {
            save: Some(SaveKey::UserSetting {
                path: vec!["status-line".into(), "icons".into()],
            }),
            ..harness(
                "View",
                "status-line.icons",
                "Glyphs",
                choice(&["nerd", "unicode", "ascii"]),
                json!("unicode"),
            )
        },
        harness(
            "View",
            "tui.bootAnimation",
            "Boot animation",
            RowKind::Toggle,
            json!(true),
        ),
        harness(
            "Prompt cache",
            "cache-control.retention",
            "Cache lifetime of new sessions",
            choice(&["long", "short"]),
            json!("long"),
        ),
        harness(
            "Side panel",
            "panel.maxWidthPct",
            "Diagram width, % of the terminal",
            RowKind::Number {
                min: Some(1.0),
                max: Some(100.0),
                step: 5.0,
                whole: false,
            },
            json!(60),
        ),
    ]
}

/// An app with the host's rows. Low motion: `/settings` switches tabs at once, so a frame drawn right after it is the
/// Settings tab and not a slide from the Agents tab.
fn app_with(settings: Vec<SettingRow>) -> App {
    let mut app = App::new(Theme::default()).with_panel_settings(PanelSettings::default().with_low_motion(true));
    let data = CommandData {
        settings,
        ..CommandData::default()
    };
    app.handle_ui(UiRequest::SetCommandData(Box::new(data)), Instant::now());
    app
}

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), Instant::now())
}

/// Types `text`, one key per character, and Enter after it. The prompt takes the text; the command runs on Enter.
fn run_command(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
}

/// The screen as text, trailing blanks trimmed, one line per row. The tab's labels and headings need the wide screen.
fn screen(app: &mut App, width: u16, height: u16) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

fn text_of(lines: &[String]) -> String {
    lines.join("\n")
}

fn line_with(lines: &[String], text: &str) -> Option<usize> {
    lines.iter().position(|line| line.contains(text))
}

/// An extension's side view: a tab that registers after the built-ins.
#[derive(Default)]
struct ExtensionTab;

impl SideView for ExtensionTab {
    fn id(&self) -> &'static str {
        "ext.probe"
    }
    fn title(&self) -> &'static str {
        "Probe"
    }
    fn icon(&self) -> ViewIcon {
        ViewIcon::Server
    }
    fn render(&mut self, _area: Rect, _buf: &mut Buffer, _cx: &RenderCtx<'_>) {}
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[test]
fn settings_is_the_last_side_tab_after_the_built_in_ones() {
    let app = App::new(Theme::default());
    assert_eq!(
        app.side().view_ids(),
        [
            "agents", "diagrams", "files", "git", "notes", "todo", "jobs", "board", "settings"
        ]
    );
}

#[test]
fn an_extension_tab_goes_before_settings() {
    let app = App::new(Theme::default()).with_side_views(vec![Box::new(ExtensionTab)]);
    let ids = app.side().view_ids();
    assert_eq!(ids.last(), Some(&"settings"), "{ids:?}");
    assert_eq!(ids[ids.len() - 2], "ext.probe", "{ids:?}");
}

#[test]
fn slash_settings_opens_the_tab_expanded_and_focused() {
    let mut app = app_with(sample_rows());
    screen(&mut app, 200, 50);
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::ALT)),
        Instant::now(),
    );
    assert!(app.side().collapsed(), "the column starts collapsed");
    run_command(&mut app, "/settings");
    assert!(!app.side().collapsed(), "/settings expands the column");
    assert!(!app.overlay_open(), "/settings is a side tab, not an overlay");
    assert_eq!(app.side().current_id(), Some("settings"));
    assert!(app.side().focused(), "the tab has the keys");
    let lines = screen(&mut app, 200, 50);
    assert!(line_with(&lines, "Boot animation").is_some(), "{}", text_of(&lines));
}

#[test]
fn the_tab_shows_a_session_section_and_a_harness_section_in_that_order() {
    let mut app = app_with(sample_rows());
    run_command(&mut app, "/settings");
    let lines = screen(&mut app, 200, 50);
    let session = line_with(&lines, "Session · this session only").expect("the Session heading");
    let harness = line_with(&lines, "Harness · every session").expect("the Harness heading");
    assert!(session < harness, "{}", text_of(&lines));
    let thinking = line_with(&lines, "Thinking level (this session)").expect("the session row");
    assert!(
        session < thinking && thinking < harness,
        "the session row is under its heading"
    );
    let boot = line_with(&lines, "Boot animation").expect("a harness row");
    assert!(boot > harness, "the harness row is under its heading");
}

#[test]
fn a_number_is_typed_and_checked_and_esc_cancels_the_edit_first() {
    let mut app = app_with(sample_rows());
    run_command(&mut app, "/settings");
    // `/` filters to the diagram width row; Enter ends the filter and keeps the list.
    press(&mut app, KeyCode::Char('/'));
    for c in "diagram".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(press(&mut app, KeyCode::Enter), None, "Enter opens the edit");
    for c in "150".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    assert_eq!(press(&mut app, KeyCode::Enter), None, "150 is over 100: refused");
    let shown = screen(&mut app, 200, 50);
    assert!(
        text_of(&shown).contains("must be a number"),
        "the edit error is under the row:\n{}",
        text_of(&shown)
    );
    press(&mut app, KeyCode::Esc);
    assert!(app.side().focused(), "Esc cancels the edit and keeps the keys");
    // The kept filter is the next Esc's; the one after gives the keys back.
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    assert!(!app.side().focused(), "the next Esc gives the keys back to the prompt");
}

#[test]
fn alt_zero_shows_the_settings_tab_from_another_tab_and_again_gives_the_keys_back() {
    let mut app = app_with(sample_rows());
    // The column is drawn once (a key reaches it when it is on screen), then alt+1 shows the Agents tab.
    screen(&mut app, 200, 50);
    press_alt(&mut app, '1');
    assert_eq!(app.side().current_id(), Some("agents"));
    press_alt(&mut app, '0');
    assert_eq!(app.side().current_id(), Some("settings"), "alt+0 is the Settings tab");
    assert!(app.side().focused());
    press_alt(&mut app, '0');
    assert!(!app.side().focused(), "alt+0 with the keys gives them back");
}

fn press_alt(app: &mut App, c: char) {
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)),
        Instant::now(),
    );
}

#[test]
fn slash_filters_the_rows_and_the_filter_line_shows_what_is_typed() {
    let mut app = app_with(sample_rows());
    run_command(&mut app, "/settings");
    press(&mut app, KeyCode::Char('/'));
    for c in "cache".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let lines = screen(&mut app, 200, 40);
    assert!(line_with(&lines, "/ cache_").is_some(), "{}", text_of(&lines));
    assert!(
        line_with(&lines, "Cache lifetime (this session)").is_some(),
        "{}",
        text_of(&lines)
    );
    assert!(
        line_with(&lines, "Cache lifetime of new sessions").is_some(),
        "{}",
        text_of(&lines)
    );
    assert!(line_with(&lines, "Boot animation").is_none(), "{}", text_of(&lines));
    press(&mut app, KeyCode::Esc);
    let lines = screen(&mut app, 200, 40);
    assert!(line_with(&lines, "Boot animation").is_some(), "Esc clears the filter");
}

#[test]
fn the_tab_as_text() {
    let mut app = app_with(sample_rows());
    run_command(&mut app, "/settings");
    let lines = screen(&mut app, 60, 30);
    insta::assert_snapshot!("settings_tab_60x30", text_of(&lines));
}

/// New rows while the screen shows a theme preview keep it pending: Esc still undoes it.
#[test]
fn new_rows_keep_a_theme_preview_pending() {
    let mut app = app_with(sample_rows());
    run_command(&mut app, "/settings");
    // The Theme row is the fifth stop: the model, thinking, cache and action rows come first.
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Right);
    let data = CommandData {
        settings: sample_rows(),
        ..CommandData::default()
    };
    app.handle_ui(UiRequest::SetCommandData(Box::new(data)), Instant::now());
    let shown = text_of(&screen(&mut app, 120, 40));
    assert!(shown.contains("‹ light ›"), "{shown}");
    press(&mut app, KeyCode::Esc);
    let shown = text_of(&screen(&mut app, 120, 40));
    assert!(shown.contains("‹ dark ›"), "Esc undid the preview: {shown}");
}
