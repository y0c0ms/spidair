//! The overlay panel over the chat: its frame at 120x40 and 80x24 (snapshots of a fixture pane over a demo run), its
//! placement and surface, and the app's key routing while it is open (Esc closes it; no key reaches the editor).

use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use spidair_tui::Theme;
use spidair_tui::app::{App, UiRequest};
use spidair_tui::footer::FooterData;
use spidair_tui::overlay::fixture::FixturePanel;
use spidair_tui::overlay::{self, Overlay};
use spidair_tui::prompt_frame::icons::{IconMode, glyphs};
use spidair_tui::source::demo_script;
use spidair_tui::theme::named;

/// The WCAG contrast of two colours, 1 to 21.
fn contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
    let light = |(r, g, b): (u8, u8, u8)| {
        let [r, g, b] = [r, g, b].map(|c| {
            let c = f64::from(c) / 255.0;
            if c <= 0.040_45 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let (a, b) = (light(a), light(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The letters and digits of `buf` that a white terminal shows with a contrast under 3, each with its colours.
fn faint_on_white(buf: &Buffer) -> Vec<String> {
    let rgb = |colour: Color, default: (u8, u8, u8)| match colour {
        Color::Rgb(r, g, b) => (r, g, b),
        _ => default,
    };
    buf.content()
        .iter()
        .filter(|cell| cell.symbol().chars().all(char::is_alphanumeric))
        .filter(|cell| contrast(rgb(cell.fg, (36, 36, 42)), rgb(cell.bg, (255, 255, 255))) < 3.0)
        .map(|cell| format!("{:?} {:?} on {:?}", cell.symbol(), cell.fg, cell.bg))
        .collect()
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

/// An app after the demo run, so the chat is visible around the overlay.
fn chat_app() -> (App, Instant) {
    let mut app = App::new(Theme::default());
    let mut now = Instant::now();
    for (pause, ev) in demo_script() {
        now += pause;
        app.handle_agent(&ev, now);
    }
    now += Duration::from_secs(5);
    app.tick(now);
    app.handle_ui(
        UiRequest::SetFooterData(Box::new(FooterData {
            cwd: "~/src/spidair".into(),
            model: Some("claude-demo".into()),
            ..FooterData::default()
        })),
        now,
    );
    (app, now)
}

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn fixture() -> Overlay {
    Overlay::Fixture(FixturePanel::new())
}

#[test]
fn overlay_frame_120x40() {
    let (mut app, _) = chat_app();
    app.open_overlay(fixture());
    assert_snapshot!(screen(&mut app, 120, 40));
}

#[test]
fn overlay_frame_80x24() {
    let (mut app, _) = chat_app();
    app.open_overlay(fixture());
    assert_snapshot!(screen(&mut app, 80, 24));
}

#[test]
fn overlay_is_centred_at_eighty_percent_and_capped_at_eighty_percent_high() {
    let area = Rect::new(0, 0, 120, 40);
    let panel = fixture();
    let rect = overlay::frame_rect(&panel, area);
    assert_eq!(rect.width, 96, "80% of 120");
    assert_eq!(rect.x, 12, "centred");
    assert!(rect.height <= 32, "80% of 40 at most: {rect:?}");
    assert_eq!(rect.y, (40 - rect.height) / 2, "centred vertically: {rect:?}");
}

#[test]
fn overlay_surface_fills_the_frame_and_clears_the_chat_under_it() {
    let area = Rect::new(0, 0, 120, 40);
    let mut buf = Buffer::filled(area, ratatui::buffer::Cell::new("X"));
    let mut panel = fixture();
    let rect = overlay::frame_rect(&panel, area);
    let surface = Color::Rgb(38, 42, 52);
    overlay::draw(
        &mut panel,
        area,
        &mut buf,
        &Theme::default(),
        Some(surface),
        glyphs(IconMode::Unicode),
    );
    let inside = (rect.x + rect.width - 2, rect.bottom() - 2);
    assert_eq!(buf[inside].bg, surface, "the surface behind the body");
    assert_eq!(buf[(rect.x, rect.y)].symbol(), "╭", "rounded corner");
    // Every cell of the frame, the blank ones too: the title and the rows write over only a few.
    let left_over = (rect.y..rect.bottom())
        .flat_map(|y| (rect.x..rect.right()).map(move |x| (x, y)))
        .find(|&at| buf[at].symbol() == "X");
    assert_eq!(left_over, None, "the chat under the frame is cleared");
    let outside = (0, 0);
    assert_eq!(
        buf[outside].symbol(),
        "X",
        "the chat is still there outside the overlay"
    );
}

#[test]
fn overlay_surface_follows_the_colour_depth() {
    let env = |vars: &'static [(&'static str, &'static str)]| {
        move |key: &str| vars.iter().find(|(k, _)| *k == key).map(|(_, v)| (*v).to_owned())
    };
    assert_eq!(
        overlay::surface(&env(&[("COLORTERM", "truecolor")]), false),
        Some(Color::Rgb(38, 42, 52))
    );
    assert_eq!(
        overlay::surface(&env(&[("TERM", "xterm-256color")]), false),
        Some(Color::Indexed(236))
    );
    assert_eq!(
        overlay::surface(&env(&[("COLORTERM", "truecolor")]), true),
        Some(Color::Rgb(244, 245, 249)),
        "a light theme has a light surface"
    );
    assert_eq!(
        overlay::surface(&env(&[("TERM", "xterm-256color")]), true),
        Some(Color::Indexed(255))
    );
    assert_eq!(overlay::surface(&env(&[("NO_COLOR", "1")]), false), None);
    assert_eq!(overlay::surface(&env(&[("TERM", "xterm")]), false), None);
}

#[test]
fn a_panel_in_the_light_theme_is_readable() {
    let light = named("light", Path::new("")).unwrap();
    let area = Rect::new(0, 0, 120, 40);
    let mut buf = Buffer::empty(area);
    let surface = overlay::surface(&|key| (key == "COLORTERM").then(|| "truecolor".to_owned()), light.light);
    overlay::draw(
        &mut fixture(),
        area,
        &mut buf,
        &light,
        surface,
        glyphs(IconMode::Unicode),
    );
    let text: String = buf.content().iter().map(ratatui::buffer::Cell::symbol).collect();
    assert!(
        text.contains("Fixture") && text.contains("Local") && text.contains("alpha"),
        "the panel is drawn: {text}"
    );
    assert_eq!(faint_on_white(&buf), [""; 0]);
}

#[test]
fn the_chat_in_the_light_theme_is_readable_code_and_thinking_included() {
    let mut app = App::new(named("light", Path::new("")).unwrap());
    let mut now = Instant::now();
    for (pause, ev) in demo_script() {
        now += pause;
        app.handle_agent(&ev, now);
    }
    app.tick(now + Duration::from_secs(5));
    let mut term = Terminal::new(TestBackend::new(120, 120)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let text: String = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect();
    assert!(
        text.contains("thought") && text.contains("# Summary"),
        "the demo thinks and shows code: {text}"
    );
    assert_eq!(faint_on_white(term.backend().buffer()), [""; 0]);
}

#[test]
fn esc_closes_the_overlay() {
    let (mut app, now) = chat_app();
    app.open_overlay(fixture());
    assert!(app.overlay_open());
    assert_eq!(app.handle_terminal(key(KeyCode::Esc), now), None);
    assert!(!app.overlay_open());
}

#[test]
fn keys_while_open_do_not_reach_the_editor() {
    let (mut app, now) = chat_app();
    app.open_overlay(fixture());
    app.handle_terminal(key(KeyCode::Char('x')), now);
    app.handle_terminal(key(KeyCode::Enter), now);
    assert_eq!(app.editor_mut().text(), "", "the editor saw nothing");
    assert!(app.overlay_open(), "the panel stays open");

    app.handle_terminal(key(KeyCode::Esc), now);
    app.handle_terminal(key(KeyCode::Char('y')), now);
    assert_eq!(
        app.editor_mut().text(),
        "y",
        "after the close the editor gets keys again"
    );
}

#[test]
fn a_pasted_text_goes_to_the_overlay_not_the_editor() {
    let (mut app, now) = chat_app();
    app.open_overlay(fixture());
    app.handle_terminal(Event::Paste("pasted".into()), now);
    assert_eq!(app.editor_mut().text(), "");
    assert!(app.overlay_open());
}

#[test]
fn draw_hides_the_cursor_while_the_overlay_is_open() {
    let (mut app, now) = chat_app();
    app.handle_terminal(key(KeyCode::Char('z')), now);
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    assert!(
        term.backend().cursor_visible(),
        "the editor shows its cursor with no overlay"
    );
    app.open_overlay(fixture());
    term.draw(|f| app.draw(f)).unwrap();
    assert!(!term.backend().cursor_visible(), "the overlay hides the cursor");
}
