//! The browser's URL bar in the app, with a fake stream: keys typed with the URL line focused never reach the prompt or
//! the page (with or without a stream), Enter with no stream asks the host to open the browser and navigates on the
//! `hello`, a click focuses the field, Alt+\ is never the browser's, the pointer's hover reaches the buttons, and a
//! failed open shows in the Browser tab.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use spidair_types::AgentEvent;
use spidair_types::Message;
use spidair_types::UserMessage;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use image::{ImageFormat, Rgb, RgbImage};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use spidair_browser_view::ViewInput;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::panel::browser::{Focus, Frame, ViewEvent};
use spidair_tui::panel::browser_feed::{BrowserFeed, BrowserRequest, FeedCommand};
use spidair_tui::panel::image::ImageMode;
use spidair_tui::panel::settings::PanelSettings;
use tokio::sync::mpsc::UnboundedReceiver;

const WIDTH: u16 = 120;
const HEIGHT: u16 = 30;
/// First body column of the side panel on a `WIDTH`-column screen at the default width.
const COLUMN_X: u16 = WIDTH - 32;
/// The screen row of the browser header (the side panel's header and rule come first).
const HEADER_ROW: u16 = 2;
/// A cell of the URL field, and the reload button's glyph cell.
const FIELD: u16 = COLUMN_X + 20;
const RELOAD: u16 = COLUMN_X + 7;

struct Fixture {
    app: App,
    events: Sender<ViewEvent>,
    commands: UnboundedReceiver<FeedCommand>,
}

fn fixture() -> Fixture {
    let (events, rx) = mpsc::channel();
    let (cmd_tx, commands) = tokio::sync::mpsc::unbounded_channel();
    let settings = PanelSettings::new(60, ImageMode::On, true)
        .expect("settings")
        .with_low_motion(true);
    let mut app = App::new(Theme::default())
        .with_browser_feed(BrowserFeed::from_channels(rx, cmd_tx))
        .with_panel_settings(settings.with_browser_tab(true));
    leave_welcome(&mut app);
    Fixture { app, events, commands }
}

fn draw(app: &mut App) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

fn screen_has(app: &mut App, text: &str) -> bool {
    let buf = draw(app);
    (0..HEIGHT).any(|y| {
        let row: String = (0..WIDTH).map(|x| buf[(x, y)].symbol()).collect();
        row.contains(text)
    })
}

fn hello() -> ViewEvent {
    ViewEvent::Hello {
        protocol: 2,
        driving: true,
        tab_id: Some(7),
        reason: None,
    }
}

fn frame() -> ViewEvent {
    let img = RgbImage::from_pixel(32, 32, Rgb([10, 20, 30]));
    let mut jpeg = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut jpeg, ImageFormat::Jpeg)
        .expect("encode test frame");
    ViewEvent::Frame(Frame {
        seq: 1,
        tab_id: 7,
        url: "https://a.test/".to_owned(),
        title: String::new(),
        ts: 1,
        width: 32,
        height: 32,
        css_width: None,
        css_height: None,
        jpeg: jpeg.into_inner(),
    })
}

/// The stream started and drawn: the column is the Browser tab.
fn streaming() -> Fixture {
    let mut f = fixture();
    f.events.send(hello()).expect("feed open");
    f.events.send(frame()).expect("feed open");
    f.app.tick(Instant::now());
    draw(&mut f.app);
    f
}

/// No stream: one run fills the side column, then the Browser tab is selected by Alt+3.
fn idle_browser_tab() -> Fixture {
    let mut f = fixture();
    let run = RunNode {
        pid: None,
        id: "run-a".into(),
        parent: None,
        agent: "runner".into(),
        model: None,
        thinking: None,
        task: "build".into(),
        status: RunStatus::Running,
        depth: 0,
        cwd: PathBuf::from("/w"),
        worktree: None,
        output: PathBuf::from("/w/out.md"),
        started_ms: 1_700_000_000_000,
        ended_ms: None,
        turns: 1,
        tool_calls: 0,
        tokens: 0,
        cache_read: 0,
        cost_usd: 0.0,
        subtree_tokens: 0,
        subtree_cost_usd: 0.0,
        allocation: None,
        activity: "reading".into(),
        question: None,
        children: vec![],
    };
    f.app.handle_ui(UiRequest::SetRuns(vec![run]), Instant::now());
    draw(&mut f.app);
    key(&mut f.app, KeyCode::Char('9'), KeyModifiers::ALT);
    draw(&mut f.app);
    assert_eq!(f.app.side().current_id(), Some("browser"));
    assert!(!f.app.browser().expect("browser view").is_active());
    f
}

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Option<AppCommand> {
    let out = app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now());
    draw(app);
    out
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        key(app, KeyCode::Char(c), KeyModifiers::NONE);
    }
}

fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
    app.handle_terminal(
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }),
        Instant::now(),
    );
}

/// What the feed got, without the viewport commands.
fn sent(f: &mut Fixture) -> Vec<FeedCommand> {
    let mut out = Vec::new();
    while let Ok(command) = f.commands.try_recv() {
        if !matches!(command, FeedCommand::Viewport { .. }) {
            out.push(command);
        }
    }
    out
}

fn url_focused(app: &App) -> bool {
    matches!(app.browser().expect("browser view").focus(), Focus::Url(_))
}

/// The URL line's text as typed.
fn url_text(app: &App) -> String {
    match app.browser().expect("browser view").focus() {
        Focus::Url(line) => line.text(),
        other => panic!("not the URL line: {other:?}"),
    }
}

/// The browser tab chosen with alt+9: the column shows it and has the keys, as an operator who walked to the tab with
/// the strip (or alt+9) has.
fn on_the_browser_tab() -> Fixture {
    let mut f = streaming();
    sent(&mut f);
    key(&mut f.app, KeyCode::Char('9'), KeyModifiers::ALT);
    assert_eq!(f.app.side().current_id(), Some("browser"));
    assert!(f.app.side().focused(), "choosing the tab hands it the keys");
    f
}

#[test]
fn chars_typed_in_the_url_line_reach_neither_the_prompt_nor_the_page_with_a_stream() {
    let mut f = streaming();
    sent(&mut f);
    key(&mut f.app, KeyCode::F(6), KeyModifiers::NONE);
    assert!(url_focused(&f.app));
    type_text(&mut f.app, "abc é");
    key(&mut f.app, KeyCode::Char('l'), KeyModifiers::CONTROL);
    key(&mut f.app, KeyCode::Tab, KeyModifiers::NONE);
    key(&mut f.app, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(f.app.editor_mut().text(), "", "nothing reached the prompt");
    assert!(sent(&mut f).is_empty(), "nothing reached the page");
    assert!(url_focused(&f.app), "Ctrl+L in the URL line does nothing");
    assert!(screen_has(&mut f.app, "abc é"), "the text is in the field");
}

#[test]
fn enter_with_a_stream_navigates_through_the_feed_and_hands_the_keys_to_the_page() {
    let mut f = streaming();
    sent(&mut f);
    key(&mut f.app, KeyCode::F(6), KeyModifiers::NONE);
    for _ in 0..30 {
        key(&mut f.app, KeyCode::Backspace, KeyModifiers::NONE);
    }
    type_text(&mut f.app, "b.test");
    assert_eq!(key(&mut f.app, KeyCode::Enter, KeyModifiers::NONE), None);
    assert_eq!(
        sent(&mut f),
        vec![FeedCommand::Input {
            id: 1,
            input: ViewInput::Navigate("https://b.test".to_owned()),
        }]
    );
    assert_eq!(f.app.browser().expect("browser view").focus(), &Focus::View);
}

#[test]
fn chars_typed_in_the_url_line_reach_nothing_without_a_stream_and_enter_opens_the_browser() {
    let mut f = idle_browser_tab();
    assert!(screen_has(&mut f.app, "Type a URL above (F6)"));
    key(&mut f.app, KeyCode::F(6), KeyModifiers::NONE);
    assert!(url_focused(&f.app), "F6 works with no stream");
    type_text(&mut f.app, "example.com");
    assert_eq!(f.app.editor_mut().text(), "", "nothing reached the prompt");
    assert!(screen_has(&mut f.app, "example.com"));
    let command = key(&mut f.app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(command, Some(AppCommand::OpenBrowser("https://example.com".to_owned())));
    assert!(!url_focused(&f.app));
    assert!(screen_has(&mut f.app, "Opening the browser"));
    assert!(sent(&mut f).is_empty(), "no stream yet: nothing to send");
    // The host opens the browser: its hello makes the view navigate to the pending URL.
    f.events.send(hello()).expect("feed open");
    f.app.tick(Instant::now());
    assert_eq!(
        sent(&mut f),
        vec![FeedCommand::Input {
            id: 1,
            input: ViewInput::Navigate("https://example.com".to_owned()),
        }]
    );
    assert_eq!(f.app.editor_mut().text(), "");
}

#[test]
fn a_failed_open_shows_in_the_tab_until_the_next_enter() {
    let mut f = idle_browser_tab();
    key(&mut f.app, KeyCode::F(6), KeyModifiers::NONE);
    type_text(&mut f.app, "example.com");
    key(&mut f.app, KeyCode::Enter, KeyModifiers::NONE);
    f.app
        .browser_request(BrowserRequest::OpenFailed("The fork is not built".to_owned()));
    assert!(screen_has(&mut f.app, "The fork is not built"));
    assert!(!screen_has(&mut f.app, "Opening the browser"));
    key(&mut f.app, KeyCode::F(6), KeyModifiers::NONE);
    type_text(&mut f.app, "x.test");
    let command = key(&mut f.app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(command, Some(AppCommand::OpenBrowser("https://x.test".to_owned())));
    assert!(!screen_has(&mut f.app, "The fork is not built"));
}

#[test]
fn esc_in_the_url_line_returns_the_keys_to_the_prompt() {
    let mut f = idle_browser_tab();
    key(&mut f.app, KeyCode::F(6), KeyModifiers::NONE);
    type_text(&mut f.app, "junk");
    key(&mut f.app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!url_focused(&f.app));
    type_text(&mut f.app, "hi");
    assert_eq!(f.app.editor_mut().text(), "hi", "the prompt has the keys again");
}

/// Alt+V is the prompt's voice key: while the URL line has the keys it turns no microphone on.
#[test]
fn the_voice_key_waits_while_the_url_line_has_the_keys() {
    let mut f = streaming();
    mouse(&mut f.app, MouseEventKind::Down(MouseButton::Left), FIELD, HEADER_ROW);
    assert!(url_focused(&f.app));
    assert_eq!(key(&mut f.app, KeyCode::Char('v'), KeyModifiers::ALT), None);
    key(&mut f.app, KeyCode::Esc, KeyModifiers::NONE);
    let sent = key(&mut f.app, KeyCode::Char('v'), KeyModifiers::ALT);
    assert!(matches!(sent, Some(AppCommand::Voice(_))), "{sent:?}");
}

#[test]
fn ctrl_l_with_the_prompt_focused_stays_the_model_selector_even_without_a_stream() {
    let mut f = idle_browser_tab();
    key(&mut f.app, KeyCode::Char('l'), KeyModifiers::CONTROL);
    assert!(!url_focused(&f.app), "not the URL line: it is /model's");
}

#[test]
fn alt_backslash_is_never_taken_by_the_browser() {
    let mut f = streaming();
    sent(&mut f);
    // With the page focused the browser would send every key to it.
    mouse(
        &mut f.app,
        MouseEventKind::Down(MouseButton::Left),
        COLUMN_X + 1,
        HEADER_ROW + 3,
    );
    assert_eq!(f.app.browser().expect("browser view").focus(), &Focus::View);
    sent(&mut f);
    key(&mut f.app, KeyCode::Char('\\'), KeyModifiers::ALT);
    assert!(sent(&mut f).is_empty(), "Alt+\\ did not go to the page");
    // With the URL line focused it does not become text.
    key(&mut f.app, KeyCode::F(6), KeyModifiers::NONE);
    key(&mut f.app, KeyCode::Char('\\'), KeyModifiers::ALT);
    let text = match f.app.browser().expect("browser view").focus() {
        Focus::Url(line) => line.text(),
        other => panic!("not the URL line: {other:?}"),
    };
    assert_eq!(text, "https://a.test/");
}

#[test]
fn a_click_on_the_field_focuses_it_with_or_without_a_stream() {
    let mut f = streaming();
    mouse(&mut f.app, MouseEventKind::Down(MouseButton::Left), FIELD, HEADER_ROW);
    assert!(url_focused(&f.app));
    let mut f = idle_browser_tab();
    mouse(&mut f.app, MouseEventKind::Down(MouseButton::Left), FIELD, HEADER_ROW);
    assert!(url_focused(&f.app));
    key(&mut f.app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!url_focused(&f.app));
}

#[test]
fn the_pointer_over_a_button_highlights_it_and_leaving_clears_it() {
    let mut f = streaming();
    let rest = draw(&mut f.app)[(RELOAD, HEADER_ROW)].bg;
    mouse(&mut f.app, MouseEventKind::Moved, RELOAD, HEADER_ROW);
    assert_ne!(draw(&mut f.app)[(RELOAD, HEADER_ROW)].bg, rest, "hovered");
    mouse(&mut f.app, MouseEventKind::Moved, 3, 10);
    assert_eq!(
        draw(&mut f.app)[(RELOAD, HEADER_ROW)].bg,
        rest,
        "the pointer left the column"
    );
}

/// Whether the side column is on screen: its right-hand cells hold a drawn cell with the panel background.
fn column_drawn(app: &mut App) -> bool {
    let buf = draw(app);
    let transcript_bg = buf[(2, HEIGHT / 2)].bg;
    (COLUMN_X..WIDTH).any(|x| buf[(x, HEIGHT / 2)].bg != transcript_bg) || screen_has_tab(&buf)
}

fn screen_has_tab(buf: &Buffer) -> bool {
    (0..HEIGHT).any(|y| {
        let row: String = (COLUMN_X..WIDTH).map(|x| buf[(x, y)].symbol()).collect();
        row.contains("Browser")
    })
}

/// Nothing in the side panel: no column is drawn.
fn hidden_column() -> Fixture {
    let mut f = fixture();
    draw(&mut f.app);
    assert!(!column_drawn(&mut f.app), "no column to start with");
    f
}

#[test]
fn f6_with_nothing_in_the_side_panel_shows_the_column_with_the_url_line_focused() {
    let mut f = hidden_column();
    // Typed in the same batch as F6, before any draw would have run for it.
    f.app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE)),
        Instant::now(),
    );
    f.app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
        Instant::now(),
    );
    assert!(url_focused(&f.app));
    assert_eq!(f.app.editor_mut().text(), "", "the first key did not reach the prompt");
    assert!(screen_has(&mut f.app, "Type a URL above (F6)"));
    assert_eq!(f.app.side().current_id(), Some("browser"));
    assert!(column_drawn(&mut f.app));
    type_text(&mut f.app, "bc.test");
    assert_eq!(f.app.editor_mut().text(), "");
    assert!(screen_has(&mut f.app, "abc.test"));
}

#[test]
fn enter_in_the_url_line_of_a_column_that_was_hidden_opens_the_browser_and_keeps_the_column() {
    let mut f = hidden_column();
    key(&mut f.app, KeyCode::F(6), KeyModifiers::NONE);
    type_text(&mut f.app, "example.com");
    let command = key(&mut f.app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(command, Some(AppCommand::OpenBrowser("https://example.com".to_owned())));
    assert!(column_drawn(&mut f.app), "the column stays while it opens");
    assert!(screen_has(&mut f.app, "Opening the browser"));
}

#[test]
fn esc_in_the_url_line_of_a_column_that_was_hidden_hides_it_again() {
    let mut f = hidden_column();
    key(&mut f.app, KeyCode::F(6), KeyModifiers::NONE);
    assert!(column_drawn(&mut f.app));
    key(&mut f.app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!url_focused(&f.app));
    assert!(!column_drawn(&mut f.app), "nothing to show: the column goes away");
}

#[test]
fn a_failed_open_keeps_the_column_with_the_message() {
    let mut f = hidden_column();
    key(&mut f.app, KeyCode::F(6), KeyModifiers::NONE);
    type_text(&mut f.app, "example.com");
    key(&mut f.app, KeyCode::Enter, KeyModifiers::NONE);
    f.app
        .browser_request(BrowserRequest::OpenFailed("The fork is not built".to_owned()));
    assert!(screen_has(&mut f.app, "The fork is not built"));
    assert!(column_drawn(&mut f.app));
}

#[test]
fn f6_from_another_tab_selects_the_browser_tab() {
    let mut f = idle_browser_tab();
    key(&mut f.app, KeyCode::Char('1'), KeyModifiers::ALT);
    assert_ne!(f.app.side().current_id(), Some("browser"));
    key(&mut f.app, KeyCode::F(6), KeyModifiers::NONE);
    assert_eq!(f.app.side().current_id(), Some("browser"));
    assert!(url_focused(&f.app));
}

/// `p` on the Browser tab, as the Files tab's `p` turns its path row into an input: the URL row takes the keys until
/// `esc` or `enter`, and every printable key builds the URL there.
#[test]
fn p_on_the_browser_tab_turns_the_url_row_into_an_input() {
    let mut f = on_the_browser_tab();
    key(&mut f.app, KeyCode::Char('p'), KeyModifiers::NONE);
    assert!(url_focused(&f.app), "`p` focused the URL row");
    assert_eq!(f.app.editor_mut().text(), "", "the `p` never reached the prompt");
    type_text(&mut f.app, "b.test");
    assert_eq!(url_text(&f.app), "https://a.test/b.test");
    assert_eq!(f.app.editor_mut().text(), "", "nothing reached the prompt");
    assert!(sent(&mut f).is_empty(), "nothing reached the page");
    assert!(screen_has(&mut f.app, "a.test/b.test"), "the field shows it");
}

/// `enter` in the row opened by `p` runs the open path once, and hands the keys to the page.
#[test]
fn enter_in_the_url_row_opened_by_p_opens_the_url_once() {
    let mut f = on_the_browser_tab();
    key(&mut f.app, KeyCode::Char('p'), KeyModifiers::NONE);
    key(&mut f.app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    assert_eq!(url_text(&f.app), "", "ctrl+u cleared the row");
    type_text(&mut f.app, "b.test");
    assert_eq!(key(&mut f.app, KeyCode::Enter, KeyModifiers::NONE), None);
    assert_eq!(
        sent(&mut f),
        vec![FeedCommand::Input {
            id: 1,
            input: ViewInput::Navigate("https://b.test".to_owned()),
        }],
        "one navigate, once"
    );
    assert_eq!(f.app.browser().expect("browser view").focus(), &Focus::View);
}

/// `esc` leaves the URL as it was: nothing is opened, the field shows the page's URL again, and the keys go back.
#[test]
fn esc_in_the_url_row_opened_by_p_leaves_the_url_unchanged() {
    let mut f = on_the_browser_tab();
    key(&mut f.app, KeyCode::Char('p'), KeyModifiers::NONE);
    type_text(&mut f.app, "junk");
    key(&mut f.app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!url_focused(&f.app));
    assert!(sent(&mut f).is_empty(), "esc opened nothing");
    assert!(screen_has(&mut f.app, "https://a.test/"), "the page's URL again");
    type_text(&mut f.app, "hi");
    assert_eq!(f.app.editor_mut().text(), "hi", "the keys went back to the prompt");
}

/// `backspace`, the arrows and `ctrl+u` edit the row, and `p` typed in it is a letter, not the key that opened it.
#[test]
fn backspace_arrows_and_ctrl_u_edit_the_url_row() {
    let mut f = on_the_browser_tab();
    key(&mut f.app, KeyCode::Char('p'), KeyModifiers::NONE);
    key(&mut f.app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    type_text(&mut f.app, "abpc");
    assert_eq!(url_text(&f.app), "abpc", "`p` is a letter in the row");
    key(&mut f.app, KeyCode::Left, KeyModifiers::NONE);
    key(&mut f.app, KeyCode::Left, KeyModifiers::NONE);
    key(&mut f.app, KeyCode::Char('X'), KeyModifiers::NONE);
    assert_eq!(url_text(&f.app), "abXpc", "the arrow moved the cursor");
    key(&mut f.app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(url_text(&f.app), "abpc", "backspace deleted behind the cursor");
    key(&mut f.app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    assert_eq!(url_text(&f.app), "", "ctrl+u cleared the row");
    assert!(url_focused(&f.app), "still editing");
}

/// A click on the URL row focuses it with the column's keys in the tab: the typed letters build the URL and `enter`
/// opens it once.
#[test]
fn a_click_on_the_url_row_then_typing_builds_and_opens_it() {
    let mut f = on_the_browser_tab();
    mouse(&mut f.app, MouseEventKind::Down(MouseButton::Left), FIELD, HEADER_ROW);
    assert!(url_focused(&f.app));
    type_text(&mut f.app, "b.test");
    assert_eq!(url_text(&f.app), "https://a.test/b.test");
    assert_eq!(f.app.editor_mut().text(), "");
    assert_eq!(key(&mut f.app, KeyCode::Enter, KeyModifiers::NONE), None);
    assert_eq!(
        sent(&mut f),
        vec![FeedCommand::Input {
            id: 1,
            input: ViewInput::Navigate("https://a.test/b.test".to_owned()),
        }]
    );
}

/// Another tab keeps its own keys: `p` opens the Files tab's path row and `/` its filter, and the letters land in
/// either, never in the URL row.
#[test]
fn typing_with_the_files_tab_selected_still_filters_it() {
    let mut f = streaming();
    sent(&mut f);
    key(&mut f.app, KeyCode::Char('3'), KeyModifiers::ALT);
    assert_eq!(f.app.side().current_id(), Some("files"));
    key(&mut f.app, KeyCode::Char('l'), KeyModifiers::CONTROL);
    type_text(&mut f.app, "abc");
    assert!(!url_focused(&f.app), "the URL row is not the Files tab's");
    assert_eq!(f.app.editor_mut().text(), "", "the path row took the letters");
    assert_eq!(sent(&mut f), [], "nothing was sent to the page");
    // `/`: the filter row, which is what the letters filter the list with.
    plain_esc(&mut f.app);
    key(&mut f.app, KeyCode::Char('/'), KeyModifiers::NONE);
    type_text(&mut f.app, "ship");
    assert!(!url_focused(&f.app), "the filter row is the Files tab's");
    assert_eq!(f.app.editor_mut().text(), "", "the filter took the letters");
    assert!(screen_has(&mut f.app, "ship"), "the filter shows what was typed");
}

/// Esc, as the terminal sends it.
fn plain_esc(app: &mut App) {
    key(app, KeyCode::Esc, KeyModifiers::NONE);
}

/// With the prompt focused the URL row is not an input: the letters are the operator's message.
#[test]
fn typing_with_the_prompt_focused_types_into_the_prompt() {
    let mut f = streaming();
    sent(&mut f);
    assert!(!f.app.side().focused(), "the prompt has the keys");
    type_text(&mut f.app, "pb");
    assert_eq!(f.app.editor_mut().text(), "pb");
    assert!(!url_focused(&f.app), "`p` did not open the URL row");
    assert_eq!(sent(&mut f), [], "nothing was sent to the page");
}

/// The collapsed column takes nothing: `p` is a letter in the prompt.
#[test]
fn a_collapsed_column_captures_no_key() {
    let mut f = streaming();
    sent(&mut f);
    f.app.handle_terminal(alt_backslash(), Instant::now());
    assert!(f.app.side().collapsed(), "the column is the rail");
    type_text(&mut f.app, "pb");
    assert_eq!(f.app.editor_mut().text(), "pb");
    assert!(!url_focused(&f.app));
}

/// Alt+\\ (the collapse toggle) as the terminal sends it.
fn alt_backslash() -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::ALT))
}

/// A conversation is open: the welcome screen's alt+1 to alt+3 are the side tabs' keys again (they resume sessions on
/// the welcome).
fn leave_welcome(app: &mut App) {
    app.handle_ui(
        UiRequest::ReplaceTranscript(vec![AgentEvent::MessageEnd {
            message: Box::new(Message::User(UserMessage::new("hi".to_owned()))),
        }]),
        Instant::now(),
    );
}
