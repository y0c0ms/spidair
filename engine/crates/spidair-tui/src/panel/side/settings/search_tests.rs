//! The search field of the Settings tab: always at the top, taken by a click or `/`, finds settings by label, description,
//! value, settings.json key and category, says how many matched, and clears with Esc or a click on `×`.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::{Value, json};

use super::*;
use crate::panel::wheel::Wheel;
use crate::settings::SessionKey;
use crate::theme::Theme;

#[expect(clippy::too_many_arguments, reason = "one field of the row each")]
fn row(section: Section, group: &str, id: &str, label: &str, kind: RowKind, value: Value, help: &str) -> SettingRow {
    SettingRow {
        id: id.into(),
        section,
        owner: None,
        group: group.into(),
        label: label.into(),
        kind,
        value,
        help: help.into(),
        warn: None,
        save: Some(SaveKey::Setting {
            path: id.split('.').map(str::to_owned).collect(),
        }),
    }
}

fn harness(group: &str, id: &str, label: &str, value: Value, help: &str) -> SettingRow {
    row(Section::Harness, group, id, label, RowKind::Toggle, value, help)
}

/// A model row (buttons), a session row, the action bar, two Voice rows, a View row, a provider and a cache row.
fn rows() -> Vec<SettingRow> {
    let button = |label: &str, command: &str| Button {
        label: label.into(),
        tone: Tone::Accent,
        command: command.into(),
    };
    vec![
        SettingRow {
            save: None,
            ..row(
                Section::Session,
                "Model",
                "session.model",
                "Model",
                RowKind::Buttons(vec![button("Change…", "model")]),
                json!("anthropic/claude-opus-5-6"),
                "The model of this session.",
            )
        },
        SettingRow {
            save: Some(SaveKey::Session {
                key: SessionKey::CacheRetention,
            }),
            ..row(
                Section::Session,
                "Prompt cache",
                "session.cacheRetention",
                "Cache lifetime (this session)",
                RowKind::Choice(vec!["long".into(), "short".into()]),
                json!("long"),
                "Keeps the prompt cached.",
            )
        },
        SettingRow {
            save: None,
            ..row(
                Section::Session,
                "",
                "session.actions",
                "",
                RowKind::Buttons(vec![button("Manage skills", "skills"), button("Restart", "restart")]),
                Value::Null,
                "Actions.",
            )
        },
        harness(
            "Voice",
            "voice.wake",
            "Wake phrase",
            json!(false),
            "Listens all the time.",
        ),
        harness(
            "Voice",
            "voice.speak",
            "Read answers aloud",
            json!(true),
            "Uses a speech server.",
        ),
        harness(
            "View",
            "tui.bootAnimation",
            "Boot animation",
            json!(true),
            "The start-up picture.",
        ),
        SettingRow {
            id: "web-search.duckduckgo".into(),
            save: Some(SaveKey::SearchProvider {
                id: "duckduckgo".into(),
            }),
            ..harness(
                "Web search",
                "web-search.duckduckgo",
                "DuckDuckGo",
                json!(true),
                "Free, no key.",
            )
        },
    ]
}

fn tab() -> SettingsSide {
    let mut tab = SettingsSide::new();
    tab.set_rows(rows());
    tab
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn typed(tab: &mut SettingsSide, text: &str) {
    for c in text.chars() {
        tab.on_key(key(KeyCode::Char(c)));
    }
}

/// `/` and then `text`.
fn search(tab: &mut SettingsSide, text: &str) {
    tab.on_key(key(KeyCode::Char('/')));
    typed(tab, text);
}

fn draw(tab: &mut SettingsSide, area: Rect, icons: IconMode) -> Buffer {
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons,
    };
    let mut buf = Buffer::empty(area);
    tab.render(area, &mut buf, &cx);
    buf
}

fn lines_of(tab: &mut SettingsSide, width: u16, height: u16) -> Vec<String> {
    let buf = draw(tab, Rect::new(0, 0, width, height), IconMode::Unicode);
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol().to_owned()).collect::<String>())
        .collect()
}

/// The labels of the rows the tab shows, by their ids.
fn shown(tab: &SettingsSide) -> Vec<String> {
    tab.page
        .shown_rows()
        .iter()
        .map(|&at| tab.rows()[at].id.clone())
        .collect()
}

fn click(tab: &mut SettingsSide, area: Rect, column: u16, row: u16) -> bool {
    tab.on_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        },
        area,
        Wheel::default(),
    )
}

/// The column of the first `needle` in `line` (by characters: every glyph here is one column).
fn column_of(line: &str, needle: &str) -> u16 {
    let (head, _) = line
        .split_once(needle)
        .unwrap_or_else(|| panic!("no {needle} in {line:?}"));
    u16::try_from(head.chars().count()).expect("a short line")
}

#[test]
fn the_field_is_there_before_any_key_and_names_itself_and_its_key() {
    let lines = lines_of(&mut tab(), 40, 20);
    assert!(lines[0].starts_with("⌕ Search settings  ( / )"), "{lines:?}");
    assert!(
        lines[1].starts_with("────"),
        "a rule keeps the field off the list: {lines:?}"
    );
    assert!(lines[2].contains("this session only"), "{lines:?}");
    assert!(!lines[0].contains('×'), "nothing to clear yet: {lines:?}");
}

#[test]
fn the_field_stays_on_top_while_the_rows_scroll() {
    let mut tab = tab();
    let first = lines_of(&mut tab, 40, 12);
    tab.on_key(key(KeyCode::End));
    let last = lines_of(&mut tab, 40, 12);
    assert_ne!(first[2..], last[2..], "the list scrolled");
    assert_eq!(first[0], last[0]);
    assert!(last[0].contains("Search settings"), "{last:?}");
}

#[test]
fn a_search_finds_a_setting_by_label_description_value_and_key() {
    for (query, want) in [
        ("boot anim", &["tui.bootAnimation"][..]),
        ("start-up", &["tui.bootAnimation"]),
        ("claude-opus", &["session.model"]),
        ("short", &[]),
        ("long", &["session.cacheRetention"]),
        ("tui.boot", &["tui.bootAnimation"]),
        ("searchRouting.providers", &["web-search.duckduckgo"]),
        ("cache-control.retention", &["session.cacheRetention"]),
        ("restart", &["session.actions"]),
        ("manage skills", &["session.actions"]),
        ("WAKE", &["voice.wake"]),
    ] {
        let mut tab = tab();
        search(&mut tab, query);
        assert_eq!(shown(&tab), want, "{query}");
    }
}

#[test]
fn a_search_for_a_category_shows_all_its_rows() {
    for (query, want) in [
        ("voice", &["voice.wake", "voice.speak"][..]),
        (
            "session",
            &["session.model", "session.cacheRetention", "session.actions"],
        ),
        ("web search", &["web-search.duckduckgo"]),
        (
            "harness",
            &[
                "voice.wake",
                "voice.speak",
                "tui.bootAnimation",
                "web-search.duckduckgo",
            ],
        ),
    ] {
        let mut tab = tab();
        search(&mut tab, query);
        assert_eq!(shown(&tab), want, "{query}");
    }
}

#[test]
fn a_row_with_no_value_does_not_answer_to_null() {
    let mut tab = tab();
    search(&mut tab, "null");
    assert_eq!(shown(&tab), Vec::<String>::new());
}

#[test]
fn the_field_says_how_many_settings_matched() {
    let mut tab = tab();
    search(&mut tab, "voice");
    let lines = lines_of(&mut tab, 40, 20);
    assert!(lines[0].contains("2 matches"), "{lines:?}");
    assert!(lines[0].trim_end().ends_with('×'), "{lines:?}");
    tab.on_key(key(KeyCode::Char('x')));
    typed(&mut tab, "zz");
    for _ in 0..3 {
        tab.on_key(key(KeyCode::Backspace));
    }
    typed(&mut tab, " wake");
    let lines = lines_of(&mut tab, 40, 20);
    assert!(lines[0].contains("1 match "), "{lines:?}");
}

#[test]
fn no_match_is_said_plainly_with_the_way_out_at_any_width() {
    let mut tab = tab();
    search(&mut tab, "zzz");
    let lines = lines_of(&mut tab, 50, 20);
    assert!(lines[0].contains("0 matches"), "{lines:?}");
    assert!(
        lines.iter().any(|l| l.contains("No setting matches \"zzz\".")),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|l| l.contains("Esc or × clears the search.")),
        "{lines:?}"
    );
    // At 20 columns the two sentences wrap; nothing of them is cut away.
    let narrow: String = lines_of(&mut tab, 20, 20)[2..]
        .iter()
        .flat_map(|l| l.chars())
        .filter(|c| !c.is_whitespace())
        .collect();
    for whole in ["Nosettingmatches\"zzz\".", "Escor×clearsthesearch."] {
        assert!(narrow.contains(whole), "{narrow}");
    }
}

#[test]
fn an_empty_result_has_no_help_of_a_hidden_row_under_it() {
    let mut tab = tab();
    search(&mut tab, "zzz");
    let text = lines_of(&mut tab, 50, 20).join("\n");
    assert!(!text.contains("The model of this session"), "{text}");
}

#[test]
fn a_click_on_the_field_takes_the_typing() {
    let mut tab = tab();
    let area = Rect::new(0, 0, 40, 20);
    lines_of(&mut tab, 40, 20);
    assert!(!tab.takes_text());
    assert!(click(&mut tab, area, 10, 0));
    assert!(tab.takes_text());
    assert!(tab.takes_esc());
    typed(&mut tab, "wake");
    assert_eq!(shown(&tab), ["voice.wake"]);
}

#[test]
fn a_click_below_the_field_is_not_the_fields() {
    let mut tab = tab();
    let area = Rect::new(0, 0, 40, 20);
    let lines = lines_of(&mut tab, 40, 20);
    assert!(!click(&mut tab, area, 10, 1), "the rule");
    let heading = lines
        .iter()
        .position(|line| line.contains("Harness · every session"))
        .expect("the Harness heading");
    assert!(
        !click(&mut tab, area, 10, u16::try_from(heading).expect("a row")),
        "a heading is not a row"
    );
    assert!(!tab.takes_text());
    assert!(click(&mut tab, area, 10, 5), "a row takes the click");
    assert!(!tab.takes_text());
}

#[test]
fn a_click_on_the_field_drops_an_open_number_edit() {
    let mut tab = SettingsSide::new();
    tab.set_rows(vec![row(
        Section::Harness,
        "View",
        "panel.width",
        "Width",
        RowKind::Number {
            min: Some(1.0),
            max: Some(100.0),
            step: 1.0,
            whole: true,
        },
        json!(60),
        "How wide.",
    )]);
    let area = Rect::new(0, 0, 40, 20);
    lines_of(&mut tab, 40, 20);
    tab.on_key(key(KeyCode::Enter));
    tab.on_key(key(KeyCode::Char('9')));
    assert!(click(&mut tab, area, 4, 0));
    typed(&mut tab, "wid");
    assert_eq!(tab.filter(), "wid");
    assert_eq!(tab.rows()[0].value, json!(60), "the unfinished number is not saved");
    assert_eq!(tab.take_request(), None);
}

#[test]
fn a_click_on_the_x_clears_the_search_and_leaves_the_field() {
    let mut tab = tab();
    let area = Rect::new(3, 2, 40, 20);
    search(&mut tab, "voice");
    let buf = draw(&mut tab, area, IconMode::Unicode);
    let top: String = (area.x..area.right()).map(|x| buf[(x, area.y)].symbol()).collect();
    let x = area.x + column_of(&top, "×");
    assert!(click(&mut tab, area, x, area.y));
    assert_eq!(tab.filter(), "");
    assert!(!tab.takes_text());
    assert_eq!(shown(&tab).len(), rows().len());
}

#[test]
fn the_x_is_an_x_in_an_ascii_terminal() {
    let mut tab = tab();
    let area = Rect::new(0, 0, 40, 20);
    search(&mut tab, "zzz");
    let buf = draw(&mut tab, area, IconMode::Ascii);
    let text: String = (0..20)
        .flat_map(|y| (0..40).map(move |x| (x, y)))
        .map(|at| buf[at].symbol().to_owned())
        .collect();
    assert!(!text.contains('×') && !text.contains('⌕'), "{text}");
    assert!(text.contains("Esc or x clears"), "{text}");
    assert!(click(&mut tab, area, 39, 0));
    assert_eq!(tab.filter(), "");
}

#[test]
fn esc_clears_and_enter_keeps_as_before() {
    let mut tab = tab();
    search(&mut tab, "voice");
    tab.on_key(key(KeyCode::Enter));
    assert!(!tab.takes_text());
    assert_eq!(shown(&tab).len(), 2);
    let lines = lines_of(&mut tab, 40, 20);
    assert!(
        lines[0].starts_with("⌕ voice"),
        "the kept text stays in the field: {lines:?}"
    );
    assert!(lines[0].contains('×'), "{lines:?}");
    // `/` again goes on with the same text.
    tab.on_key(key(KeyCode::Char('/')));
    typed(&mut tab, " wake");
    assert_eq!(shown(&tab), ["voice.wake"]);
    assert!(tab.on_key(key(KeyCode::Esc)));
    assert_eq!(tab.filter(), "");
    assert!(!tab.takes_text());
    assert!(!tab.on_key(key(KeyCode::Esc)), "then Esc goes back to the prompt");
}

#[test]
fn clearing_keeps_the_cursor_on_the_setting_that_was_found() {
    let mut tab = tab();
    search(&mut tab, "boot");
    tab.on_key(key(KeyCode::Enter));
    tab.on_key(key(KeyCode::Esc));
    assert_eq!(
        tab.page.cursor_row().map(|row| row.id.as_str()),
        Some("tui.bootAnimation")
    );
    let lines = lines_of(&mut tab, 40, 12);
    assert!(lines.iter().any(|l| l.contains("› Boot animation")), "{lines:?}");
}

#[test]
fn pasted_text_goes_into_the_field_that_has_the_keys_only() {
    let mut tab = tab();
    assert!(!tab.on_paste("voice"));
    assert_eq!(tab.filter(), "");
    tab.on_key(key(KeyCode::Char('/')));
    assert!(tab.on_paste("wake\nphrase"));
    assert_eq!(shown(&tab), ["voice.wake"]);
}

#[test]
fn losing_the_keys_leaves_the_field_and_keeps_the_text() {
    let mut tab = tab();
    search(&mut tab, "voice");
    tab.lost_focus();
    assert!(!tab.takes_text());
    assert_eq!(tab.filter(), "voice");
}

#[test]
fn a_long_search_keeps_its_end_and_the_x_in_view() {
    let mut tab = tab();
    search(&mut tab, "abcdefghijklmnopqrstuvwxyz0123456789END");
    let lines = lines_of(&mut tab, 24, 16);
    assert!(lines[0].contains("END"), "{lines:?}");
    assert!(lines[0].trim_end().ends_with('×'), "{lines:?}");
}

#[test]
fn the_field_fits_every_width_the_column_can_have() {
    for width in 8..=80u16 {
        let mut tab = tab();
        let idle = lines_of(&mut tab, width, 16);
        // The longest placeholder that is whole.
        if width >= 26 {
            assert!(idle[0].contains("Search settings  ( / )"), "{width}: {idle:?}");
        } else if width >= 17 {
            assert!(idle[0].contains("Search settings"), "{width}: {idle:?}");
            assert!(!idle[0].contains('…'), "{width}: {idle:?}");
        } else {
            assert!(idle[0].contains("Search"), "{width}: {idle:?}");
        }
        search(&mut tab, "voice");
        let typing = lines_of(&mut tab, width, 16);
        if width >= 12 {
            assert!(typing[0].contains("voice"), "{width}: {typing:?}");
        }
        assert!(typing[0].ends_with('×'), "{width}: {typing:?}");
        if width >= 22 {
            assert!(typing[0].contains('2'), "the count: {width}: {typing:?}");
        }
    }
}

#[test]
fn a_very_low_tab_still_shows_the_field() {
    for height in 1..=9u16 {
        let mut tab = tab();
        let lines = lines_of(&mut tab, 30, height);
        assert!(lines[0].contains("Search settings"), "{height}: {lines:?}");
        search(&mut tab, "zzz");
        let lines = lines_of(&mut tab, 30, height);
        assert!(lines[0].contains("zzz"), "{height}: {lines:?}");
    }
}

#[test]
fn the_tab_keys_name_the_search() {
    assert!(tab().key_help().iter().any(|k| k.key == "/" && k.action == "search"));
}

#[test]
fn the_count_is_spelled_out_while_the_typed_text_keeps_its_room_and_stands_apart_from_it() {
    let mut tab = tab();
    search(&mut tab, "voice");
    // The mark, `[voice ]`, a space, the count, a space and the `×`: 22 columns hold the words.
    let lines = lines_of(&mut tab, 22, 16);
    assert!(lines[0].ends_with("] 2 matches ×"), "{lines:?}");
    // One column less and the number stands alone, still apart from the field.
    let lines = lines_of(&mut tab, 21, 16);
    assert!(lines[0].ends_with("] 2 ×"), "{lines:?}");
}

#[test]
fn a_rule_stands_under_the_field_from_ten_rows_on() {
    let mut tab = tab();
    assert!(lines_of(&mut tab, 40, 10)[1].starts_with("────"));
    assert!(!lines_of(&mut tab, 40, 9)[1].starts_with("────"));
}

#[test]
fn a_click_beside_the_tab_does_not_clear_the_search() {
    let mut tab = tab();
    let area = Rect::new(3, 2, 40, 20);
    search(&mut tab, "voice");
    draw(&mut tab, area, IconMode::Unicode);
    assert!(!click(&mut tab, area, area.right(), area.y));
    assert_eq!(tab.filter(), "voice");
}
