//! `/usage`'s popup in the app: it opens over the chat, takes the keys until closed, and stands back for a question.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::oneshot;

use super::{App, GlyphTier, UiRequest};
use crate::overlay::Overlay;
use crate::overlay::fixture::FixturePanel;
use crate::overlay::usage::UsageProvider;
use crate::theme::Theme;

fn screen(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(100, 30)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    buf.content().iter().map(ratatui::buffer::Cell::symbol).collect()
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), Instant::now());
}

fn answer(app: &mut App) {
    let provider = UsageProvider {
        label: "Anthropic".into(),
        note: Some("connected".into()),
        ..UsageProvider::default()
    };
    app.handle_ui(UiRequest::Usage(vec![provider]), Instant::now());
}

#[test]
fn the_answer_opens_a_popup_that_esc_closes() {
    let mut app = App::new(Theme::default());
    answer(&mut app);
    assert!(app.overlay_open());
    assert!(screen(&mut app).contains("Provider Usage"));
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Esc);
    assert!(!app.overlay_open());
    assert!(!screen(&mut app).contains("Provider Usage"));
    assert_eq!(app.editor.text(), "", "the popup had the keys");
}

/// The popup takes every key, so a question may not sit behind it: it goes in front, and an Enter meant to close the
/// popup does not answer it. The popup is back after the answer.
#[test]
fn a_question_goes_in_front_of_the_popup() {
    for popup_first in [true, false] {
        let mut app = App::new(Theme::default());
        let (reply, mut answered) = oneshot::channel();
        let question = UiRequest::Confirm {
            title: "Allow it?".into(),
            message: "now".into(),
            reply,
        };
        if popup_first {
            answer(&mut app);
            app.handle_ui(question, Instant::now());
        } else {
            app.handle_ui(question, Instant::now());
            answer(&mut app);
        }
        assert!(!app.overlay_open(), "{popup_first}");
        assert!(screen(&mut app).contains("Allow it?"), "{popup_first}");
        if popup_first {
            press(&mut app, KeyCode::Enter);
            assert!(answered.try_recv().is_err(), "the typed Enter answered the question");
        }
        press(&mut app, KeyCode::Esc);
        assert!(screen(&mut app).contains("Provider Usage"), "{popup_first}");
        assert!(app.overlay_open(), "{popup_first}");
    }
}

/// A newer answer takes the open popup's place; another panel in front stays, and the popup waits for it.
#[test]
fn a_newer_answer_replaces_the_popup_only() {
    let newer = || {
        UiRequest::Usage(vec![UsageProvider {
            label: "Newer".into(),
            ..UsageProvider::default()
        }])
    };
    let mut app = App::new(Theme::default());
    answer(&mut app);
    app.handle_ui(newer(), Instant::now());
    let shown = screen(&mut app);
    assert!(shown.contains("Newer") && !shown.contains("connected"), "{shown}");

    let mut app = App::new(Theme::default());
    app.open_overlay(Overlay::Fixture(FixturePanel::new()));
    app.handle_ui(newer(), Instant::now());
    assert!(!screen(&mut app).contains("Provider Usage"));
    press(&mut app, KeyCode::Esc);
    assert!(screen(&mut app).contains("Newer"));
}

/// The popup takes the app's glyph set: ascii marks only under the ascii one.
#[test]
fn the_popup_follows_the_glyph_set() {
    for (tier, ascii) in [(GlyphTier::Ascii, true), (GlyphTier::Unicode, false)] {
        let mut app = App::new(Theme::default());
        app.glyph_tier = tier;
        let provider = UsageProvider {
            label: "Anthropic".into(),
            error: Some("HTTP 401".into()),
            ..UsageProvider::default()
        };
        app.handle_ui(UiRequest::Usage(vec![provider]), Instant::now());
        let shown = screen(&mut app);
        assert_eq!(shown.contains("x HTTP 401"), ascii, "{shown}");
        assert_eq!(shown.contains("✕ HTTP 401"), !ascii, "{shown}");
    }
}
