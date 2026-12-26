//! The URL bar and the toolbar of [`BrowserView`]: the edit, submit and cancel state machine, the opening flow without a
//! stream, the no-stream body, the foot, hover and disabled buttons, the spinner, and snapshots of the header in each
//! state.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton as TermButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use unicode_width::UnicodeWidthStr;

use super::header::{Look, glyph};
use super::*;
use crate::panel::image::{Caps, ImageMode};
use crate::prompt_frame::icons::IconMode;
use crate::theme::Token;

const ROWS: u16 = 5;

fn view() -> BrowserView {
    BrowserView::with_caps(ImageMode::Off, Caps::default())
}

fn hello() -> ViewEvent {
    ViewEvent::Hello {
        protocol: 2,
        driving: false,
        tab_id: Some(1),
        reason: None,
    }
}

fn nav(url: &str, back: bool, forward: bool) -> ViewEvent {
    ViewEvent::Nav {
        tab_id: Some(1),
        url: url.to_owned(),
        title: Some("A title".to_owned()),
        can_back: back,
        can_forward: forward,
    }
}

/// A view with a stream, on `https://a.test/`.
fn streaming() -> BrowserView {
    let mut v = view();
    v.apply(hello());
    v.apply(nav("https://a.test/", false, false));
    v
}

fn press(v: &mut BrowserView, code: KeyCode) -> Option<(u64, ViewInput)> {
    v.key(KeyEvent::new(code, KeyModifiers::NONE), Instant::now())
}

fn type_text(v: &mut BrowserView, text: &str) {
    for c in text.chars() {
        press(v, KeyCode::Char(c));
    }
}

fn clear_line(v: &mut BrowserView) {
    for _ in 0..80 {
        press(v, KeyCode::Backspace);
    }
}

fn draw_with(v: &mut BrowserView, width: u16, mode: IconMode, ms: u64, low_motion: bool) -> Buffer {
    let area = Rect::new(0, 0, width, ROWS);
    let mut buf = Buffer::empty(area);
    let look = Look {
        theme: &DEFAULT_THEME,
        icons: mode,
        now: v.epoch + Duration::from_millis(ms),
        low_motion,
    };
    v.render_with(area, &mut buf, look);
    buf
}

fn draw(v: &mut BrowserView, width: u16) -> Buffer {
    draw_with(v, width, IconMode::Unicode, 0, false)
}

fn row(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn click(v: &mut BrowserView, column: u16) -> Option<(u64, ViewInput)> {
    v.mouse(
        mouse(MouseEventKind::Down(TermButton::Left), column, 0),
        Instant::now(),
        Wheel::default(),
    )
}

fn hover(v: &mut BrowserView, column: u16) {
    v.mouse(
        mouse(MouseEventKind::Moved, column, 0),
        Instant::now(),
        Wheel::default(),
    );
}

// Column of each button's glyph: the slots are three cells wide.
const BACK: u16 = 1;
const FORWARD: u16 = 4;
const RELOAD: u16 = 7;
const PICK: u16 = 10;
const FIELD: u16 = 14;

fn bg(buf: &Buffer, x: u16) -> ratatui::style::Color {
    buf[(x, 0)].bg
}

#[test]
fn esc_returns_the_focus_to_the_prompt_or_to_the_view() {
    let mut v = streaming();
    v.focus_url();
    type_text(&mut v, "junk");
    assert_eq!(press(&mut v, KeyCode::Esc), None);
    assert_eq!(v.focus(), &Focus::Prompt, "opened from the prompt: back to the prompt");
    assert_eq!(v.url(), "https://a.test/", "the text reverted");

    v.focus = Focus::View;
    v.focus_url();
    type_text(&mut v, "junk");
    assert_eq!(press(&mut v, KeyCode::Esc), None);
    assert_eq!(v.focus(), &Focus::View, "opened from the page: back to the page");
    v.focus_url();
    assert_eq!(v.url_edit().map(UrlLine::text).as_deref(), Some("https://a.test/"));
}

#[test]
fn esc_from_the_page_without_a_stream_goes_to_the_prompt() {
    let mut v = streaming();
    v.focus = Focus::View;
    v.focus_url();
    v.end();
    assert!(v.url_focused(), "ending the stream keeps the URL line");
    press(&mut v, KeyCode::Esc);
    assert_eq!(v.focus(), &Focus::Prompt);
}

#[test]
fn enter_with_a_stream_sends_navigate_and_focuses_the_view() {
    let mut v = streaming();
    v.focus_url();
    clear_line(&mut v);
    type_text(&mut v, "b.test/x");
    let sent = press(&mut v, KeyCode::Enter);
    assert!(
        matches!(sent, Some((1, ViewInput::Navigate(ref url))) if url == "https://b.test/x"),
        "{sent:?}"
    );
    assert_eq!(v.focus(), &Focus::View);
    assert!(v.is_loading() && v.is_spinning());
    assert_eq!(v.take_open_request(), None, "a stream needs no open");
}

#[test]
fn text_that_is_not_an_address_is_searched() {
    let mut v = streaming();
    v.focus_url();
    clear_line(&mut v);
    type_text(&mut v, "rust lifetimes");
    let sent = press(&mut v, KeyCode::Enter);
    assert!(
        matches!(sent, Some((_, ViewInput::Navigate(ref url))) if url == "https://duckduckgo.com/?q=rust%20lifetimes"),
        "{sent:?}"
    );
    v.set_search_url("https://s.test/?q={query}");
    v.focus_url();
    clear_line(&mut v);
    type_text(&mut v, "cats");
    let sent = press(&mut v, KeyCode::Enter);
    assert!(matches!(sent, Some((_, ViewInput::Navigate(ref url))) if url == "https://s.test/?q=cats"));
}

#[test]
fn enter_without_a_stream_opens_then_navigates_after_the_hello() {
    let mut v = view();
    v.focus_url();
    type_text(&mut v, "example.com");
    assert_eq!(press(&mut v, KeyCode::Enter), None, "nothing to send yet");
    assert_eq!(v.focus(), &Focus::Prompt);
    assert!(v.is_opening() && v.is_spinning());
    assert_eq!(v.take_open_request().as_deref(), Some("https://example.com"));
    assert_eq!(v.take_open_request(), None, "an open request is taken once");
    assert_eq!(
        v.shown_url(),
        "https://example.com",
        "the field keeps the URL while opening"
    );
    assert_eq!(v.take_queued_input(), None);

    v.apply(hello());
    assert!(!v.is_opening());
    let queued = v.take_queued_input();
    assert!(
        matches!(queued, Some((1, ViewInput::Navigate(ref url))) if url == "https://example.com"),
        "{queued:?}"
    );
    assert_eq!(v.take_queued_input(), None);
    assert!(v.is_loading(), "the navigation is in flight");
    v.apply(nav("https://example.com/", false, false));
    assert!(!v.is_spinning());
}

#[test]
fn open_failed_shows_in_the_body_until_the_next_enter() {
    let mut v = view();
    v.focus_url();
    type_text(&mut v, "example.com");
    press(&mut v, KeyCode::Enter);
    v.take_open_request();
    assert!(row(&draw(&mut v, 60), 1).contains("Opening the browser…"));
    v.open_failed("The BrowserMCP fork is not built");
    assert!(!v.is_opening() && !v.is_spinning());
    let buf = draw(&mut v, 20);
    let body: Vec<String> = (1..ROWS - 1).map(|y| row(&buf, y).trim_end().to_owned()).collect();
    assert_eq!(
        body,
        ["The BrowserMCP fork", "is not built", ""],
        "wrapped to the width"
    );
    assert_eq!(buf[(0, 1)].fg, DEFAULT_THEME.color(Token::Error), "in the error colour");
    // Esc and a new edit keep it; the next Enter clears it.
    v.focus_url();
    press(&mut v, KeyCode::Esc);
    assert!(row(&draw(&mut v, 60), 1).contains("The BrowserMCP fork"));
    v.focus_url();
    type_text(&mut v, "b.test");
    press(&mut v, KeyCode::Enter);
    assert!(
        !row(&draw(&mut v, 60), 1).contains("fork"),
        "the error is gone after Enter"
    );
}

#[test]
fn a_stream_that_ends_while_opening_says_so() {
    let mut v = view();
    v.focus_url();
    type_text(&mut v, "localhost:3000");
    press(&mut v, KeyCode::Enter);
    v.end();
    assert!(!v.is_opening());
    assert!(row(&draw(&mut v, 60), 1).contains("closed before it opened"));
}

#[test]
fn a_refused_entry_stays_in_the_line_with_its_error_in_the_foot() {
    let mut v = streaming();
    v.focus_url();
    clear_line(&mut v);
    type_text(&mut v, "javascript:alert(1)");
    assert_eq!(press(&mut v, KeyCode::Enter), None);
    assert!(v.url_focused());
    assert!(row(&draw(&mut v, 60), ROWS - 1).contains("only http, https and about:blank"));
}

#[test]
fn keys_typed_in_the_url_line_are_taken_and_ctrl_keys_are_not_text() {
    let mut v = streaming();
    v.focus_url();
    clear_line(&mut v);
    for (code, mods) in [
        (KeyCode::Char('l'), KeyModifiers::CONTROL),
        (KeyCode::Char('r'), KeyModifiers::CONTROL),
        (KeyCode::Char('\\'), KeyModifiers::ALT),
        (KeyCode::Left, KeyModifiers::ALT),
        (KeyCode::Tab, KeyModifiers::NONE),
    ] {
        assert_eq!(v.key(KeyEvent::new(code, mods), Instant::now()), None, "{code:?}");
    }
    assert_eq!(
        v.url_edit().map(UrlLine::text).as_deref(),
        Some(""),
        "none of them is text"
    );
    type_text(&mut v, "é ☕");
    assert_eq!(v.url_edit().map(UrlLine::text).as_deref(), Some("é ☕"));
}

#[test]
fn a_paste_goes_into_the_url_line_without_a_stream() {
    let mut v = view();
    v.focus_url();
    assert_eq!(v.paste("a.test/x\n", Instant::now()), None);
    assert_eq!(v.url_edit().map(UrlLine::text).as_deref(), Some("a.test/x"));
}

#[test]
fn the_no_page_ack_error_shows_in_the_foot_until_a_page_arrives() {
    let mut v = streaming();
    let (id, _) = v.send(ViewInput::Reload, Instant::now());
    v.apply(ViewEvent::Ack {
        id,
        ok: false,
        error: Some("no page in view".to_owned()),
    });
    let foot = row(&draw(&mut v, 80), ROWS - 1);
    assert!(
        foot.contains("No page in view: rebuild the fork (spidair browser setup)"),
        "{foot:?}"
    );
    assert!(!v.is_loading());
    v.apply(nav("https://a.test/b", false, false));
    assert!(
        row(&draw(&mut v, 80), ROWS - 1).contains("F6 url"),
        "a page ends the message"
    );
    // A refused navigation says so, in the fork's words, until a page arrives.
    let (id, _) = v.send(ViewInput::Reload, Instant::now());
    v.apply(ViewEvent::Ack {
        id,
        ok: false,
        error: Some("tab closed".to_owned()),
    });
    let foot = row(&draw(&mut v, 80), ROWS - 1);
    assert!(foot.contains("The page did not open: tab closed"), "{foot:?}");
    assert_eq!(v.refusal(), Some("The page did not open: tab closed"));
    v.apply(nav("https://a.test/c", false, false));
    assert_eq!(v.refusal(), None, "a page ends the message");
    // A refused input that is not a navigation (a key while the page loads) says nothing.
    let (id, _) = v.send(
        ViewInput::Key {
            action: spidair_browser_view::KeyAction::Press,
            key: "a".to_owned(),
            text: Some("a".to_owned()),
            modifiers: 0,
        },
        Instant::now(),
    );
    v.apply(ViewEvent::Ack {
        id,
        ok: false,
        error: Some("busy".to_owned()),
    });
    assert!(row(&draw(&mut v, 80), ROWS - 1).contains("F6 url"));
}

#[test]
fn the_body_without_a_stream_is_the_hint_and_the_foot_the_key_hint() {
    let mut v = view();
    let buf = draw(&mut v, 60);
    assert!(row(&buf, 1).starts_with("Type a URL above (F6) to open the browser."));
    assert_eq!(buf[(0, 1)].fg, DEFAULT_THEME.color(Token::Dim));
    assert_eq!(
        row(&buf, ROWS - 1).trim_end(),
        "p/F6 url · ctrl+l in page · ctrl+r reload · alt+←/→ history"
    );
    let narrow = draw(&mut v, 36);
    let foot = row(&narrow, ROWS - 1);
    assert!(
        foot.trim_end().ends_with('…') && foot.starts_with("p/F6 url"),
        "{foot:?}"
    );
    v.focus_url();
    assert_eq!(row(&draw(&mut v, 60), ROWS - 1).trim_end(), "enter go · esc cancel");
}

/// The foot names who has the keys: the prompt (how to take them), the page (they are the page's), the URL line.
#[test]
fn the_foot_hint_follows_the_focus() {
    let mut v = streaming();
    assert!(
        row(&draw(&mut v, 80), ROWS - 1).starts_with("p/F6 url"),
        "the prompt has the keys: the hint says how to take them"
    );
    v.focus = Focus::View;
    assert_eq!(
        row(&draw(&mut v, 80), ROWS - 1).trim_end(),
        "page has the keys · esc releases · ctrl+l url",
        "the page has the keys: every printable key is the page's"
    );
    v.focus_url();
    assert_eq!(row(&draw(&mut v, 80), ROWS - 1).trim_end(), "enter go · esc cancel");
}

#[test]
fn the_field_shows_the_url_cut_in_the_middle_the_placeholder_or_the_full_edit() {
    let mut v = view();
    let empty = draw(&mut v, 60);
    assert!(row(&empty, 0).contains("Search or type a URL"));
    v.apply(hello());
    v.apply(nav(
        "https://shop.example.test/products/shoes/running?size=44&colour=red",
        false,
        false,
    ));
    let long = row(&draw(&mut v, 40), 0);
    assert!(
        long.contains('…') && long.contains("https://") && long.trim_end().ends_with("colour=red"),
        "{long:?}"
    );
    assert_eq!(long.chars().count(), 40);
    // Editing shows the text itself, with the cursor in view at the end, in the accent colour.
    v.focus_url();
    let buf = draw(&mut v, 40);
    assert!(row(&buf, 0).trim_end().ends_with("colour=red"), "{:?}", row(&buf, 0));
    assert!(!row(&buf, 0).contains('…'));
    assert_eq!(buf[(FIELD, 0)].fg, DEFAULT_THEME.color(Token::Accent));
    let cursor = buf
        .content()
        .iter()
        .filter(|c| c.modifier.contains(Modifier::REVERSED))
        .count();
    assert_eq!(cursor, 1, "one cell is the cursor");
}

#[test]
fn a_click_on_the_field_focuses_it_with_or_without_a_stream() {
    let mut v = view();
    draw(&mut v, 60);
    assert_eq!(click(&mut v, FIELD), None);
    assert!(v.url_focused());
    let mut v = streaming();
    draw(&mut v, 60);
    v.focus = Focus::View;
    assert_eq!(click(&mut v, 30), None);
    assert!(v.url_focused());
    press(&mut v, KeyCode::Esc);
    assert_eq!(v.focus(), &Focus::View, "back to the page");
    // The gap between the buttons and the field is not the field.
    let mut v = streaming();
    draw(&mut v, 60);
    assert_eq!(click(&mut v, 12), None);
    assert!(!v.url_focused());
}

#[test]
fn buttons_hover_and_disabled_ones_do_neither() {
    let mut v = streaming();
    let rest = draw(&mut v, 60);
    let normal = bg(&rest, RELOAD);
    // Reload is enabled: hover changes its background; a move onto it asks for a redraw.
    hover(&mut v, RELOAD);
    assert!(v.take_redraw());
    let over = draw(&mut v, 60);
    assert_ne!(bg(&over, RELOAD), normal, "hover");
    assert_eq!(bg(&over, RELOAD), DEFAULT_THEME.color(Token::SelectedBg));
    assert_eq!(bg(&over, BACK), normal, "only the hovered one");
    hover(&mut v, RELOAD);
    assert!(!v.take_redraw(), "no change, no redraw");
    // Back has no history: dim, and no hover.
    assert!(over[(BACK, 0)].modifier.contains(Modifier::DIM));
    hover(&mut v, BACK);
    assert_eq!(bg(&draw(&mut v, 60), BACK), normal, "a disabled button does not hover");
    assert_eq!(click(&mut v, BACK), None, "and its click does nothing");
    assert_eq!(click(&mut v, FORWARD), None);
    // The pointer leaves the header.
    hover(&mut v, RELOAD);
    v.mouse(mouse(MouseEventKind::Moved, 3, 2), Instant::now(), Wheel::default());
    assert_eq!(bg(&draw(&mut v, 60), RELOAD), normal, "off the header: no hover");
    // The field hovers too.
    hover(&mut v, 30);
    assert_eq!(bg(&draw(&mut v, 60), 30), DEFAULT_THEME.color(Token::SelectedBg));
}

#[test]
fn history_buttons_enable_with_the_nav_and_click() {
    let mut v = streaming();
    v.apply(nav("https://a.test/2", true, true));
    let buf = draw(&mut v, 60);
    assert!(!buf[(BACK, 0)].modifier.contains(Modifier::DIM));
    assert!(!buf[(FORWARD, 0)].modifier.contains(Modifier::DIM));
    assert!(matches!(
        click(&mut v, BACK),
        Some((_, ViewInput::History(Direction::Back)))
    ));
    assert!(matches!(
        click(&mut v, FORWARD),
        Some((_, ViewInput::History(Direction::Forward)))
    ));
    // Hover shows on an enabled history button.
    hover(&mut v, BACK);
    assert_eq!(bg(&draw(&mut v, 60), BACK), DEFAULT_THEME.color(Token::SelectedBg));
}

#[test]
fn reload_and_pick_need_a_stream() {
    let mut v = view();
    let buf = draw(&mut v, 60);
    for x in [RELOAD, PICK] {
        assert!(
            buf[(x, 0)].modifier.contains(Modifier::DIM),
            "column {x} is dim without a stream"
        );
        assert_eq!(click(&mut v, x), None);
    }
    assert!(!v.picking());
    assert_eq!(v.take_pick_request(), None);
}

#[test]
fn the_reload_button_spins_while_loading_and_a_nav_stops_it() {
    let mut v = streaming();
    assert_eq!(draw(&mut v, 60)[(RELOAD, 0)].symbol(), "r");
    click(&mut v, RELOAD);
    assert!(v.is_spinning());
    let a = draw_with(&mut v, 60, IconMode::Unicode, 0, false)[(RELOAD, 0)]
        .symbol()
        .to_owned();
    let b = draw_with(&mut v, 60, IconMode::Unicode, 100, false)[(RELOAD, 0)]
        .symbol()
        .to_owned();
    assert_ne!(a, b, "the frames move");
    assert!(
        crate::prompt_frame::icons::glyphs(IconMode::Unicode)
            .spinner
            .contains(&a.as_str()),
        "spinner frame: {a:?}"
    );
    let still_a = draw_with(&mut v, 60, IconMode::Unicode, 0, true)[(RELOAD, 0)]
        .symbol()
        .to_owned();
    let still_b = draw_with(&mut v, 60, IconMode::Unicode, 100, true)[(RELOAD, 0)]
        .symbol()
        .to_owned();
    assert_eq!(still_a, still_b, "low motion: one frame");
    let ascii: Vec<String> = (0..4)
        .map(|i| {
            draw_with(&mut v, 60, IconMode::Ascii, i * 100, false)[(RELOAD, 0)]
                .symbol()
                .to_owned()
        })
        .collect();
    assert_eq!(ascii, ["|", "/", "-", "\\"]);
    v.apply(nav("https://a.test/", false, false));
    assert_eq!(draw(&mut v, 60)[(RELOAD, 0)].symbol(), "r");
}

#[test]
fn the_pick_button_is_reversed_while_picking() {
    let mut v = streaming();
    assert!(!draw(&mut v, 60)[(PICK, 0)].modifier.contains(Modifier::REVERSED));
    click(&mut v, PICK);
    assert!(v.picking());
    assert!(draw(&mut v, 60)[(PICK, 0)].modifier.contains(Modifier::REVERSED));
}

#[test]
fn a_narrow_column_clips_the_buttons_and_never_panics() {
    let mut v = streaming();
    for width in 1..16 {
        let buf = draw(&mut v, width);
        assert_eq!(buf.area.width, width);
    }
}

#[test]
fn glyph_widths_are_one_cell_in_every_mode() {
    for mode in [IconMode::Nerd, IconMode::Unicode, IconMode::Ascii] {
        for button in geometry::BUTTONS {
            assert_eq!(glyph(button, mode).chars().count(), 1, "{button:?} {mode:?}");
            assert_eq!(glyph(button, mode).width(), 1, "{button:?} {mode:?}");
        }
    }
}

/// One cell per style class of the header row: `D` dim, `R` reversed, `H` hover background, `b` button background,
/// `.` none.
fn style_row(buf: &Buffer) -> String {
    let hover = DEFAULT_THEME.color(Token::SelectedBg);
    let plain = DEFAULT_THEME.color(Token::UserMessageBg);
    (0..buf.area.width)
        .map(|x| {
            let cell = &buf[(x, 0)];
            if cell.modifier.contains(Modifier::REVERSED) {
                'R'
            } else if cell.modifier.contains(Modifier::DIM) {
                'D'
            } else if cell.bg == hover {
                'H'
            } else if cell.bg == plain {
                'b'
            } else {
                '.'
            }
        })
        .collect()
}

/// The header in each state, at `width` columns and in `mode`: the glyph row, its style row, and the foot.
fn states(width: u16, mode: IconMode) -> String {
    let long = "https://shop.example.test/products/shoes/running?size=44&colour=red";
    let mut out = String::new();
    let mut add = |label: &str, v: &mut BrowserView, ms: u64| {
        let buf = draw_with(v, width, mode, ms, false);
        writeln!(
            out,
            "{label}\n|{}|\n|{}|\n|{}|",
            row(&buf, 0),
            style_row(&buf),
            row(&buf, ROWS - 1)
        )
        .ok();
    };
    add("placeholder (no stream)", &mut view(), 0);
    let mut v = streaming();
    v.apply(nav(long, false, false));
    add("long url, no history", &mut v, 0);
    v.apply(nav(long, true, false));
    add("back only", &mut v, 0);
    v.apply(nav("https://a.test/", true, true));
    add("history both", &mut v, 0);
    hover(&mut v, BACK);
    add("hover back", &mut v, 0);
    hover(&mut v, 30);
    add("hover field", &mut v, 0);
    v.clear_hover();
    v.toggle_pick();
    add("picking", &mut v, 0);
    v.cancel_pick();
    click(&mut v, RELOAD);
    add("loading, frame 0", &mut v, 0);
    add("loading, frame 3", &mut v, 300);
    v.apply(nav(long, true, false));
    v.focus_url();
    add("editing the long url", &mut v, 0);
    let mut o = view();
    o.focus_url();
    type_text(&mut o, "example.com");
    press(&mut o, KeyCode::Enter);
    add("opening (no stream, pending url)", &mut o, 0);
    out
}

macro_rules! snapshot {
    ($name:ident, $width:expr, $mode:expr) => {
        #[test]
        fn $name() {
            insta::assert_snapshot!(states($width, $mode));
        }
    };
}

snapshot!(header_nerd_36, 36, IconMode::Nerd);
snapshot!(header_nerd_60, 60, IconMode::Nerd);
snapshot!(header_unicode_36, 36, IconMode::Unicode);
snapshot!(header_unicode_60, 60, IconMode::Unicode);
snapshot!(header_ascii_36, 36, IconMode::Ascii);
snapshot!(header_ascii_60, 60, IconMode::Ascii);
