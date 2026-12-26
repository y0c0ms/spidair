//! The settings page model: the rows channel (registry), navigation, value changes, the inline number edit, the save
//! keys and the render of the page's lines.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use insta::assert_snapshot;
use ratatui::text::Line;
use serde_json::{Value, json};
use spidair_tui::Theme;
use spidair_tui::Token;
use spidair_tui::settings::{
    Dir, MAX_ROWS, PageAction, Registry, RowKind, SaveKey, SettingRow, SettingsPage, clamp, next_value, parse_number,
    value_text,
};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ch(c: char) -> KeyEvent {
    key(KeyCode::Char(c))
}

fn row(id: &str, group: &str, kind: RowKind, value: Value) -> SettingRow {
    SettingRow {
        section: spidair_tui::settings::Section::Harness,
        owner: None,
        id: id.to_owned(),
        group: group.to_owned(),
        label: id.rsplit('.').next().unwrap_or(id).to_owned(),
        kind,
        value,
        help: format!("help of {id}"),
        warn: None,
        save: None,
    }
}

fn saved(mut row: SettingRow, path: &[&str]) -> SettingRow {
    row.save = Some(SaveKey::Setting {
        path: path.iter().map(|s| (*s).to_owned()).collect(),
    });
    row
}

fn toggle(id: &str, group: &str, value: bool) -> SettingRow {
    row(id, group, RowKind::Toggle, Value::Bool(value))
}

fn choice(id: &str, group: &str, list: &[&str], value: &str) -> SettingRow {
    let list = list.iter().map(|s| (*s).to_owned()).collect();
    row(id, group, RowKind::Choice(list), json!(value))
}

fn number(id: &str, group: &str, min: f64, max: f64, step: f64, value: f64) -> SettingRow {
    row(
        id,
        group,
        RowKind::Number {
            min: Some(min),
            max: Some(max),
            step,
            whole: false,
        },
        json!(value),
    )
}

/// The id of the row under the cursor, `"<save-all>"` on the action.
fn at(page: &SettingsPage) -> String {
    page.cursor_row()
        .map_or_else(|| "<save-all>".to_owned(), |r| r.id.clone())
}

/// The plain text of rendered lines, one per line.
fn text(lines: &[Line<'static>]) -> String {
    lines
        .iter()
        .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn sample() -> SettingsPage {
    SettingsPage::new(vec![
        choice("subagents.mode", "Subagents", &["auto", "ask", "off"], "auto"),
        toggle("subagents.parallel", "Subagents", true),
        number("panel.width", "Panel", 1.0, 100.0, 5.0, 60.0),
    ])
}

// Navigation

#[test]
fn cursor_starts_on_first_row_and_skips_headings() {
    let mut page = sample();
    assert_eq!(at(&page), "subagents.mode");
    page.handle_key(key(KeyCode::Down));
    assert_eq!(at(&page), "subagents.parallel");
    page.handle_key(key(KeyCode::Down));
    assert_eq!(at(&page), "panel.width", "the Panel heading between groups is skipped");
    page.handle_key(key(KeyCode::Down));
    assert_eq!(at(&page), "<save-all>", "the Actions heading is skipped too");
}

#[test]
fn navigation_does_not_wrap() {
    let mut page = sample();
    page.handle_key(key(KeyCode::Up));
    assert_eq!(at(&page), "subagents.mode", "up at the top stays");
    for _ in 0..10 {
        page.handle_key(key(KeyCode::Down));
    }
    assert_eq!(at(&page), "<save-all>", "down at the bottom stays");
    page.handle_key(key(KeyCode::Up));
    assert_eq!(at(&page), "panel.width");
}

#[test]
fn page_with_no_rows_has_only_the_action() {
    let mut page = SettingsPage::new(Vec::new());
    assert_eq!(at(&page), "<save-all>");
    assert_eq!(
        page.handle_key(key(KeyCode::Enter)),
        PageAction::SaveAll { entries: Vec::new() }
    );
}

// Values

#[test]
fn toggle_flips_on_enter_space_and_arrows() {
    let mut page = SettingsPage::new(vec![toggle("a.on", "G", true)]);
    assert_eq!(
        page.handle_key(key(KeyCode::Enter)),
        PageAction::Change {
            id: "a.on".into(),
            value: json!(false)
        }
    );
    assert_eq!(
        page.cursor_row().map(|r| r.value.clone()),
        Some(json!(false)),
        "the page keeps the new value"
    );
    assert_eq!(
        page.handle_key(ch(' ')),
        PageAction::Change {
            id: "a.on".into(),
            value: json!(true)
        }
    );
    assert_eq!(
        page.handle_key(key(KeyCode::Left)),
        PageAction::Change {
            id: "a.on".into(),
            value: json!(false)
        }
    );
    assert_eq!(
        page.handle_key(key(KeyCode::Right)),
        PageAction::Change {
            id: "a.on".into(),
            value: json!(true)
        }
    );
}

#[test]
fn choice_cycles_forward_and_back_with_wrap() {
    let mut page = SettingsPage::new(vec![choice("a.mode", "G", &["a", "b", "c"], "a")]);
    let change = |value: &str| PageAction::Change {
        id: "a.mode".into(),
        value: json!(value),
    };
    assert_eq!(page.handle_key(key(KeyCode::Right)), change("b"));
    assert_eq!(page.handle_key(key(KeyCode::Right)), change("c"));
    assert_eq!(
        page.handle_key(key(KeyCode::Right)),
        change("a"),
        "forward wraps to the first"
    );
    assert_eq!(
        page.handle_key(key(KeyCode::Left)),
        change("c"),
        "back wraps to the last"
    );
    assert_eq!(page.handle_key(key(KeyCode::Left)), change("b"));
    assert_eq!(page.handle_key(key(KeyCode::Enter)), change("c"), "enter moves forward");
}

#[test]
fn next_value_matches_the_kinds() {
    let t = toggle("a.on", "G", false);
    assert_eq!(next_value(&t, &json!(false), Dir::Enter), json!(true));
    let c = choice("a.mode", "G", &["x", "y"], "y");
    assert_eq!(next_value(&c, &json!("y"), Dir::Forward), json!("x"));
    assert_eq!(next_value(&c, &json!("x"), Dir::Back), json!("y"));
    let n = number("a.n", "G", 0.0, 10.0, 2.5, 1.0);
    assert_eq!(next_value(&n, &json!(1), Dir::Forward), json!(3.5));
    assert_eq!(clamp(-3.0, Some(0.0), Some(10.0)), 0.0);
    assert_eq!(clamp(30.0, None, Some(10.0)), 10.0);
    assert_eq!(clamp(-30.0, None, None), -30.0);
}

#[test]
fn number_steps_and_clamps_with_arrows() {
    let mut page = SettingsPage::new(vec![number("a.n", "G", 0.0, 10.0, 4.0, 9.0)]);
    let change = |value: i64| PageAction::Change {
        id: "a.n".into(),
        value: json!(value),
    };
    assert_eq!(
        page.handle_key(key(KeyCode::Right)),
        change(10),
        "steps past the max clamp to it"
    );
    assert_eq!(page.handle_key(key(KeyCode::Right)), change(10));
    assert_eq!(page.handle_key(key(KeyCode::Left)), change(6));
    assert_eq!(page.handle_key(key(KeyCode::Left)), change(2));
    assert_eq!(
        page.handle_key(key(KeyCode::Left)),
        change(0),
        "steps past the min clamp to it"
    );
    assert_eq!(page.handle_key(key(KeyCode::Left)), change(0));
}

#[test]
fn parse_number_checks_range_and_text() {
    let n = number("a.n", "G", 1.0, 100.0, 1.0, 5.0);
    assert_eq!(parse_number(&n, " 42 "), Some(42.0));
    assert_eq!(parse_number(&n, "0"), None);
    assert_eq!(parse_number(&n, "101"), None);
    assert_eq!(parse_number(&n, ""), None);
    assert_eq!(parse_number(&n, "x"), None);
    let t = toggle("a.on", "G", true);
    assert_eq!(value_text(&t, &json!(true)), "on");
    assert_eq!(value_text(&t, &json!(false)), "off");
}

// Inline number edit

#[test]
fn number_edit_accepts_an_in_range_value() {
    let mut page = sample();
    page.handle_key(key(KeyCode::Down));
    page.handle_key(key(KeyCode::Down));
    assert_eq!(page.handle_key(key(KeyCode::Enter)), PageAction::None);
    assert!(page.is_editing());
    for c in ['7', '5'] {
        page.handle_key(ch(c));
    }
    assert_eq!(
        page.handle_key(key(KeyCode::Enter)),
        PageAction::Change {
            id: "panel.width".into(),
            value: json!(75)
        }
    );
    assert!(!page.is_editing());
}

#[test]
fn number_edit_rejects_out_of_range_and_keeps_the_edit_open() {
    let mut page = sample();
    page.handle_key(key(KeyCode::Down));
    page.handle_key(key(KeyCode::Down));
    page.handle_key(key(KeyCode::Enter));
    for c in ['1', '5', '0'] {
        page.handle_key(ch(c));
    }
    assert_eq!(page.handle_key(key(KeyCode::Enter)), PageAction::None);
    assert!(page.is_editing(), "a rejected value keeps the edit open");
    let lines = page.render(80, &Theme::default());
    assert!(
        text(&lines).contains("must be a number from 1 to 100"),
        "error line under the row:\n{}",
        text(&lines)
    );
    assert_eq!(
        page.cursor_row().map(|r| r.value.clone()),
        Some(json!(60.0)),
        "the value did not change"
    );

    page.handle_key(key(KeyCode::Backspace));
    page.handle_key(key(KeyCode::Backspace));
    page.handle_key(key(KeyCode::Backspace));
    page.handle_key(ch('8'));
    assert_eq!(
        page.handle_key(key(KeyCode::Enter)),
        PageAction::Change {
            id: "panel.width".into(),
            value: json!(8)
        }
    );
}

#[test]
fn number_edit_accepts_only_number_characters() {
    let mut page = SettingsPage::new(vec![number("a.n", "G", -10.0, 10.0, 1.0, 0.0)]);
    page.handle_key(key(KeyCode::Enter));
    page.handle_key(ch('a'));
    page.handle_key(ch('-'));
    page.handle_key(ch('2'));
    page.handle_key(ch('.'));
    page.handle_key(ch('5'));
    assert_eq!(
        page.handle_key(key(KeyCode::Enter)),
        PageAction::Change {
            id: "a.n".into(),
            value: json!(-2.5)
        }
    );
}

#[test]
fn esc_cancels_the_edit_and_does_not_close_the_page() {
    let mut page = sample();
    page.handle_key(key(KeyCode::Down));
    page.handle_key(key(KeyCode::Down));
    page.handle_key(key(KeyCode::Enter));
    page.handle_key(ch('3'));
    assert_eq!(page.handle_key(key(KeyCode::Esc)), PageAction::None);
    assert!(!page.is_editing());
    assert_eq!(page.cursor_row().map(|r| r.value.clone()), Some(json!(60.0)));
    assert_eq!(
        page.handle_key(key(KeyCode::Esc)),
        PageAction::Close,
        "a second esc closes"
    );
}

#[test]
fn keys_other_than_the_edit_keys_do_nothing_during_an_edit() {
    // The row has a save key, so an `s` that reached the page's own keys would save it.
    let mut page = SettingsPage::new(vec![saved(
        number("panel.width", "Panel", 1.0, 100.0, 5.0, 60.0),
        &["panel", "width"],
    )]);
    page.handle_key(key(KeyCode::Enter));
    assert_eq!(
        page.handle_key(ch('s')),
        PageAction::None,
        "s is not a save while typing"
    );
    assert_eq!(page.handle_key(key(KeyCode::Down)), PageAction::None);
    assert_eq!(at(&page), "panel.width", "the cursor stays on the edited row");
    assert!(page.is_editing());
}

// Save keys, close and save-all

#[test]
fn s_saves_the_row_with_its_path_and_value() {
    let mut page = SettingsPage::new(vec![saved(
        choice("subagents.mode", "S", &["auto", "off"], "auto"),
        &["subagents", "mode"],
    )]);
    page.handle_key(key(KeyCode::Right));
    assert_eq!(
        page.handle_key(ch('s')),
        PageAction::Save {
            id: "subagents.mode".into(),
            save: SaveKey::Setting {
                path: vec!["subagents".into(), "mode".into()],
            },
            value: json!("off"),
        }
    );
    assert_eq!(
        page.handle_key(ch('S')),
        PageAction::Save {
            id: "subagents.mode".into(),
            save: SaveKey::Setting {
                path: vec!["subagents".into(), "mode".into()],
            },
            value: json!("off"),
        }
    );
}

#[test]
fn s_on_a_row_without_a_save_key_does_nothing() {
    let mut page = SettingsPage::new(vec![toggle("a.on", "G", true)]);
    assert_eq!(page.handle_key(ch('s')), PageAction::None);
}

#[test]
fn esc_closes_the_page() {
    let mut page = sample();
    assert_eq!(page.handle_key(key(KeyCode::Esc)), PageAction::Close);
}

#[test]
fn key_release_is_ignored() {
    let mut page = sample();
    let release = KeyEvent {
        code: KeyCode::Down,
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Release,
        state: KeyEventState::NONE,
    };
    assert_eq!(page.handle_key(release), PageAction::None);
    assert_eq!(at(&page), "subagents.mode");
}

#[test]
fn save_all_collects_only_rows_with_a_save_key() {
    let mut page = SettingsPage::new(vec![
        saved(toggle("a.on", "G", true), &["a", "on"]),
        toggle("b.on", "G", false),
        saved(number("c.n", "H", 0.0, 9.0, 1.0, 3.0), &["c", "n"]),
    ]);
    page.handle_key(key(KeyCode::Enter));
    for _ in 0..10 {
        page.handle_key(key(KeyCode::Down));
    }
    assert_eq!(
        page.handle_key(key(KeyCode::Enter)),
        PageAction::SaveAll {
            entries: vec![
                (
                    SaveKey::Setting {
                        path: vec!["a".into(), "on".into()]
                    },
                    json!(false)
                ),
                (
                    SaveKey::Setting {
                        path: vec!["c".into(), "n".into()]
                    },
                    json!(3.0)
                )
            ],
        }
    );
}

// Registry

fn from_a(_: &Value) -> Vec<SettingRow> {
    vec![toggle("x.one", "A", true), toggle("x.two", "A", true)]
}

fn from_b(_: &Value) -> Vec<SettingRow> {
    vec![toggle("x.one", "B", false), toggle("y.one", "B", false)]
}

fn from_a_again(_: &Value) -> Vec<SettingRow> {
    vec![toggle("z.one", "A2", true)]
}

fn labels(rows: &[SettingRow]) -> Vec<(String, String)> {
    rows.iter().map(|r| (r.id.clone(), r.group.clone())).collect()
}

#[test]
fn registry_first_id_wins_in_owner_order() {
    let mut reg = Registry::default();
    reg.register("a", from_a);
    reg.register("b", from_b);
    assert_eq!(reg.owners(), vec!["a".to_owned(), "b".to_owned()]);
    assert_eq!(
        labels(&reg.rows(&json!({}))),
        vec![
            ("x.one".into(), "A".into()),
            ("x.two".into(), "A".into()),
            ("y.one".into(), "B".into()),
        ]
    );
}

#[test]
fn registry_reregister_replaces_the_source_and_keeps_its_place() {
    let mut reg = Registry::default();
    reg.register("a", from_a);
    reg.register("b", from_b);
    reg.register("a", from_a_again);
    assert_eq!(
        reg.owners(),
        vec!["a".to_owned(), "b".to_owned()],
        "the owner keeps its place"
    );
    assert_eq!(
        labels(&reg.rows(&json!({}))),
        vec![
            ("z.one".into(), "A2".into()),
            ("x.one".into(), "B".into()),
            ("y.one".into(), "B".into())
        ]
    );
}

#[test]
fn registry_passes_the_settings_value_to_sources() {
    fn from_settings(settings: &Value) -> Vec<SettingRow> {
        let on = settings["flag"].as_bool().unwrap_or(false);
        vec![toggle("s.flag", "S", on)]
    }
    let mut reg = Registry::default();
    reg.register(String::from("s"), from_settings);
    let rows = reg.rows(&json!({ "flag": true }));
    assert_eq!(rows[0].value, json!(true));
}

// Render

#[test]
fn render_at_80_columns() {
    let mut page = SettingsPage::new(vec![
        choice("subagents.mode", "Subagents", &["auto", "ask", "off"], "auto"),
        toggle("subagents.parallel", "Subagents", true),
        number("panel.width", "Panel", 1.0, 100.0, 5.0, 60.0),
    ]);
    page.handle_key(key(KeyCode::Down));
    assert_snapshot!("render_80", text(&page.render(80, &Theme::default())));
}

#[test]
fn render_at_120_columns_with_warning_and_edit_error() {
    let mut risky = number("panel.width", "Panel", 1.0, 100.0, 5.0, 95.0);
    risky.warn = Some("A width above 80 leaves little room for the transcript.".into());
    let mut page = SettingsPage::new(vec![
        choice("subagents.mode", "Subagents", &["auto", "ask", "off"], "auto"),
        toggle("subagents.parallel", "Subagents", true),
        risky,
    ]);
    page.handle_key(key(KeyCode::Down));
    page.handle_key(key(KeyCode::Down));
    page.handle_key(key(KeyCode::Enter));
    page.handle_key(ch('9'));
    page.handle_key(ch('9'));
    page.handle_key(ch('9'));
    page.handle_key(key(KeyCode::Enter));
    assert_snapshot!("render_120", text(&page.render(120, &Theme::default())));
}

#[test]
fn highlighted_row_uses_the_accent_token_and_warning_the_warning_token() {
    let theme = Theme::default();
    let mut risky = toggle("a.on", "G", true);
    risky.warn = Some("careful".into());
    let mut page = SettingsPage::new(vec![risky, toggle("b.on", "G", false)]);
    let lines = page.render(60, &theme);
    let first = &lines[1];
    assert_eq!(first.spans[0].style.fg, Some(theme.color(Token::Accent)));
    let last = lines.last().expect("the warning line");
    assert_eq!(text(std::slice::from_ref(last)), "careful");
    assert_eq!(last.spans[0].style.fg, Some(theme.color(Token::Warning)));
    page.handle_key(key(KeyCode::Down));
    let lines = page.render(60, &theme);
    assert_eq!(
        lines.len(),
        6,
        "5 item lines and the help line, no warning on an unwarned row"
    );
}

#[test]
fn rows_window_never_exceeds_max_rows_and_follows_the_cursor() {
    let rows: Vec<SettingRow> = (0..40)
        .map(|i| toggle(&format!("g.r{i:02}"), "Long", i % 2 == 0))
        .collect();
    let mut page = SettingsPage::new(rows);
    let help_only = page.render(80, &Theme::default());
    assert_eq!(help_only.len(), MAX_ROWS + 1, "16 item lines and the help line");
    assert!(text(&help_only).contains("g.r00") && !text(&help_only).contains("g.r39"));

    for _ in 0..39 {
        page.handle_key(key(KeyCode::Down));
    }
    let lines = page.render(80, &Theme::default());
    assert_eq!(lines.len(), MAX_ROWS + 1);
    let body = text(&lines);
    assert!(body.contains("g.r39"), "the cursor row is in view");
    assert!(!body.contains("g.r00"), "the top rows scrolled away");
}

#[test]
fn rows_window_is_capped_with_the_warning_and_the_error_lines() {
    let mut rows: Vec<SettingRow> = (0..30)
        .map(|i| number(&format!("g.n{i:02}"), "Long", 0.0, 9.0, 1.0, 1.0))
        .collect();
    rows[5].warn = Some("careful".into());
    let mut page = SettingsPage::new(rows);
    for _ in 0..5 {
        page.handle_key(key(KeyCode::Down));
    }
    page.handle_key(key(KeyCode::Enter));
    page.handle_key(ch('-'));
    page.handle_key(key(KeyCode::Enter));
    let lines = page.render(80, &Theme::default());
    assert_eq!(
        lines.len(),
        MAX_ROWS + 3,
        "16 item lines, the error, the help line and the warning"
    );
}
