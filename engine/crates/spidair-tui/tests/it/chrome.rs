//! Snapshots of the chrome around the editor: dialogs, footer, widgets. Buffers are shown with their styles so
//! colors (thinking level, notification levels) are part of the snapshot.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use insta::assert_snapshot;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;
use spidair_tui::dialog::{Confirm, Dialog, Input, Select, SelectItem};
use spidair_tui::footer::{Footer, FooterData};
use spidair_tui::widgets::{Level, Placement, Widgets};
use spidair_tui::{Component, Theme};
use spidair_types::{AgentEvent, AssistantEvent, AssistantMessage, Cost, Message, Usage};

fn render(c: &mut impl Component, width: u16) -> String {
    let area = Rect::new(0, 0, width, c.height(width));
    let mut buf = Buffer::empty(area);
    c.render(area, &mut buf, &Theme::default());
    format!("{buf:?}")
}

fn keys(c: &mut impl Component, text: &str) {
    for ch in text.chars() {
        c.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
}

fn press(c: &mut impl Component, code: KeyCode, times: usize) {
    for _ in 0..times {
        c.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }
}

fn models() -> Select {
    let items = [
        ("claude-sonnet-4-5", "Anthropic, fast"),
        ("claude-opus-4-1", "Anthropic, strongest"),
        ("gpt-5", "OpenAI"),
        ("gpt-5-mini", "OpenAI, cheap"),
        ("gemini-2.5-pro", "Google"),
    ];
    Select::new(
        "Select model",
        items.map(|(l, d)| SelectItem {
            label: l.into(),
            description: Some(d.into()),
        }),
    )
}

#[test]
fn select_unfiltered() {
    assert_snapshot!(render(
        &mut models().with_description("Pick the model for this session"),
        50
    ));
}

#[test]
fn select_filtered() {
    let mut s = models();
    keys(&mut s, "gpt");
    press(&mut s, KeyCode::Down, 1);
    assert_snapshot!(render(&mut s, 50));
}

#[test]
fn select_scrolled() {
    let mut s = Select::new("Session", (1..=40).map(|i| format!("session {i:02}")));
    press(&mut s, KeyCode::Down, 2);
    assert_snapshot!("select_scrolled_top", render(&mut s, 30));
    press(&mut s, KeyCode::PageDown, 2);
    assert_snapshot!("select_scrolled_middle", render(&mut s, 30));
}

#[test]
fn input_placeholder() {
    assert_snapshot!(render(
        &mut Input::new("Session name").with_placeholder("e.g. refactor-auth"),
        40
    ));
}

#[test]
fn input_typed_scrolls() {
    let mut i = Input::new("Session name").with_description("Shown in the footer");
    keys(&mut i, "a fairly long name with 中文 in it");
    assert_snapshot!(render(&mut i, 24));
}

#[test]
fn input_masked() {
    let mut i = Dialog::Input(Input::new("API key").masked());
    keys(&mut i, "sk-secret");
    assert_snapshot!(render(&mut i, 30));
}

#[test]
fn confirm() {
    let mut c = Dialog::Confirm(Confirm::new("Delete session?", "This cannot be undone."));
    press(&mut c, KeyCode::Down, 1);
    assert_snapshot!(render(&mut c, 40));
}

fn footer_data() -> FooterData {
    FooterData {
        plan: false,
        cwd: "~/src/spidair".into(),
        git_branch: Some("engine/tui-chrome".into()),
        session_name: Some("chrome".into()),
        model: Some("claude-sonnet-4-5".into()),
        provider: Some("anthropic".into()),
        thinking_level: Some("high".into()),
        context_used: Some(152_000),
        context_window: 200_000,
        tokens_in: 1_234_567,
        tokens_out: 45_600,
        cache_read: 980_000,
        cache_write: 12_000,
        cost: 1.2345,
        jobs: 2,
        statuses: BTreeMap::from([
            ("b-lint".into(), "lint ok".into()),
            ("a-mcp".into(), "mcp: 3\nservers".into()),
        ]),
        usage: None,
        wait_note: None,
        swarm: 0,
        streaming: None,
        ..FooterData::default()
    }
}

#[test]
fn footer_widths() {
    for width in [120, 80, 40] {
        let mut f = Footer::new(footer_data());
        assert_snapshot!(format!("footer_{width}"), render(&mut f, width));
    }
}

#[test]
fn footer_minimal() {
    let mut f = Footer::new(FooterData {
        cwd: "~".into(),
        context_window: 128_000,
        ..FooterData::default()
    });
    assert_snapshot!(render(&mut f, 60));
}

/// The footer's rows as text, one string per row.
fn footer_rows(f: &mut Footer, width: u16) -> Vec<String> {
    let area = Rect::new(0, 0, width, f.height(width));
    let mut buf = Buffer::empty(area);
    f.render(area, &mut buf, &Theme::default());
    buf.content()
        .chunks(usize::from(width))
        .map(|row| row.iter().map(ratatui::buffer::Cell::symbol).collect())
        .collect()
}

#[test]
fn footer_follows_streamed_usage() {
    // Usage is cumulative per message in the stream; the footer shows the running totals after each event.
    let usage = |input, output, cost| Usage {
        input,
        output,
        total_tokens: input + output,
        cost: Cost {
            total: cost,
            ..Cost::default()
        },
        ..Usage::default()
    };
    let streamed = |u| AgentEvent::MessageUpdate {
        assistant_message_event: AssistantEvent::Usage { usage: u },
    };
    let end = |u| AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(AssistantMessage {
            usage: u,
            ..AssistantMessage::default()
        })),
    };
    let mut f = Footer::new(FooterData {
        context_window: 1000,
        ..FooterData::default()
    });
    let steps = [
        // The context counts finished messages only: it shows "?" until the answer ends.
        (
            streamed(usage(1200, 0, 0.0012)),
            "$0.0012",
            "⛁ ?/1k \u{F0142} ↑ 1.2k \u{F0142} ↓ 0",
        ),
        (
            streamed(usage(1200, 300, 0.0021)),
            "$0.0021",
            "⛁ ?/1k \u{F0142} ↑ 1.2k \u{F0142} ↓ 300",
        ),
        (
            end(usage(1200, 310, 0.0022)),
            "$0.0022",
            "⛁ 151%/1k \u{F0142} ↑ 1.2k \u{F0142} ↓ 310",
        ),
    ];
    for (event, cost, bottom) in steps {
        f.data.add_event(&event);
        let rows = footer_rows(&mut f, 120);
        assert!(rows[0].contains(cost), "{:?}", rows[0]);
        assert!(rows[1].starts_with(bottom), "{:?}", rows[1]);
    }
}

#[test]
fn footer_override() {
    let mut f = Footer::new(footer_data());
    f.set_override(Some(vec![Line::from("custom footer".magenta())]));
    assert_snapshot!(render(&mut f, 30));
}

fn widgets_buffer(w: &Widgets, width: u16) -> String {
    let (above, below) = (w.height_above(width), w.height_below(width));
    let mut buf = Buffer::empty(Rect::new(0, 0, width, above + 1 + below));
    let theme = Theme::default();
    w.render_above(Rect::new(0, 0, width, above), &mut buf, &theme);
    buf.set_string(0, above, "[editor]", ratatui::style::Style::new());
    w.render_below(Rect::new(0, above + 1, width, below), &mut buf, &theme);
    format!("{buf:?}")
}

#[test]
fn widgets_above_and_below() {
    let mut w = Widgets::new(&Theme::default());
    let lines = |prefix: &str, n: usize| Some((1..=n).map(|i| Line::from(format!("{prefix} {i}"))).collect());
    w.set_widget("todo", lines("todo", 2), Placement::AboveEditor);
    w.set_widget("long", lines("row", 11), Placement::AboveEditor);
    w.set_widget("hint", lines("below", 1), Placement::BelowEditor);
    assert_snapshot!(widgets_buffer(&w, 30));
}

#[test]
fn working_indicator_at_fixed_time() {
    let mut w = Widgets::new(&Theme::default());
    let t0 = Instant::now();
    w.set_working(Some("Working... (esc to interrupt)".into()), t0);
    w.tick(t0);
    w.tick(t0 + Duration::from_millis(250));
    assert_snapshot!(widgets_buffer(&w, 40));
}

#[test]
fn notifications_per_level() {
    let mut w = Widgets::new(&Theme::default());
    let t0 = Instant::now();
    w.notify("Session saved", Level::Info, t0);
    w.notify("Model has no vision", Level::Warning, t0);
    w.notify("Provider returned 529", Level::Error, t0);
    assert_snapshot!(widgets_buffer(&w, 40));
    w.tick(t0 + Duration::from_secs(5));
    assert_eq!(w.height_above(40), 1, "the error waits for a key");
    w.key_pressed(t0 + Duration::from_secs(5));
    assert_eq!(w.height_above(40), 0);
}

#[test]
fn header_slot() {
    let mut w = Widgets::new(&Theme::default());
    w.set_header(Some(vec![Line::from("spidair".bold()), Line::from("v0.1")]));
    let mut buf = Buffer::empty(Rect::new(0, 0, 12, w.header_height()));
    w.render_header(buf.area, &mut buf);
    assert_snapshot!(format!("{buf:?}"));
}
