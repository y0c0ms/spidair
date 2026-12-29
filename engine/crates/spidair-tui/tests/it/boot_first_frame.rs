//! The first screen (`boot::first_frame`): the welcome is the empty transcript's content until the first input.

use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_tui::app::{App, UiRequest};
use spidair_tui::boot::first_frame::{FirstFrame, RECENT_DELAY};
use spidair_tui::boot::welcome_data::{self, Recent, WelcomeInfo, WelcomeSession, WelcomeUsage};
use spidair_tui::theme::Theme;

const W: u16 = 100;
const H: u16 = 30;

// One UI frame of the app, as the UI thread draws it.
fn draw(app: &mut App) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(W, H)).unwrap();
    term.draw(|frame| app.draw(frame)).unwrap();
    term.backend().buffer().clone()
}

fn text(buf: &Buffer) -> String {
    (0..H)
        .map(|y| (0..W).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn key(c: char) -> Event {
    Event::Key(KeyEvent {
        code: KeyCode::Char(c),
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    })
}

#[test]
fn welcome_stays_while_the_prompt_is_typed() {
    let mut app = App::new(Theme::default());
    // The title is letter-spaced (welcome.ts): the version is the text to look for.
    let header = format!("v{}", env!("CARGO_PKG_VERSION"));
    assert!(
        text(&draw(&mut app)).contains(&header),
        "the welcome header on the empty transcript"
    );
    app.handle_terminal(key('a'), Instant::now());
    assert!(
        text(&draw(&mut app)).contains(&header),
        "typing without sending keeps the welcome: it goes with the first message or a resumed session"
    );
}

#[test]
fn nothing_is_drawn_once_the_transcript_has_entries() {
    let first = FirstFrame::new(welcome_data::placeholder());
    let area = Rect::new(0, 0, W, H);
    let mut buf = Buffer::empty(area);
    first.draw_if_empty(&mut buf, area, false);
    assert!(
        buf.content.iter().all(|c| c.symbol() == " "),
        "no welcome over a transcript"
    );
    first.draw_if_empty(&mut buf, area, true);
    assert!(
        buf.content.iter().any(|c| c.symbol() != " "),
        "the welcome over an empty transcript"
    );
}

#[test]
fn the_header_shows_the_startup_version_and_model() {
    let info = WelcomeInfo {
        version: "9.8.7".into(),
        model: Some("claude-haiku-5-5".into()),
        extensions: 0,
        context_files: 0,
    };
    let mut app = App::new(Theme::default()).with_welcome_info(info);
    let shown = text(&draw(&mut app));
    assert!(shown.contains("v9.8.7"), "the startup version in the header");
    assert!(shown.contains("claude-haiku-5-5"), "the startup model in the header");
}

const TITLE: &str = "the earlier question";

fn recent() -> Recent {
    Recent {
        sessions: vec![WelcomeSession {
            id: "earlier".into(),
            title: TITLE.into(),
            named: false,
            model: Some("claude-haiku-5-5".into()),
            mtime_ms: 1,
        }],
        activity: None,
        extensions: 0,
        context_files: 0,
        usage: WelcomeUsage::empty(),
    }
}

#[test]
fn the_resume_list_comes_a_second_after_the_first_ui_tick() {
    let mut app = App::new(Theme::default());
    let t0 = Instant::now();
    assert!(
        !text(&draw(&mut app)).contains("Resume"),
        "nothing is said of the sessions before they are read"
    );
    // The reads finish during the boot: the boot's frames and the first UI frame keep the placeholder.
    app.handle_ui(UiRequest::SetRecent(Box::new(recent())), t0);
    assert!(
        !text(&draw(&mut app)).contains("Resume"),
        "no change before the first tick"
    );
    app.tick(t0);
    assert!(
        !text(&draw(&mut app)).contains(TITLE),
        "still the placeholder right after the first tick"
    );
    app.tick(t0 + RECENT_DELAY.checked_sub(Duration::from_millis(1)).unwrap());
    assert!(!text(&draw(&mut app)).contains(TITLE), "not before the delay");
    app.tick(t0 + RECENT_DELAY);
    assert!(text(&draw(&mut app)).contains(TITLE), "the Resume list after a second");
}
