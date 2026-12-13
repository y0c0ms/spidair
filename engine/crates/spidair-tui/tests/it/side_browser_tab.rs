//! The Browser tab in the app, driven by a fake stream: the stream's start selects the tab when the column opens for it
//! (`panel.autoOpenBrowser` on) and otherwise marks it with a dot once a page arrives (a bare connect does not); selecting
//! the tab clears the dot. The feed is built
//! with `BrowserFeed::from_channels`, so the test sends crate event values with no socket.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use spidair_types::AgentEvent;
use spidair_types::Message;
use spidair_types::UserMessage;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Modifier;
use spidair_browser_view::Frame;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::Theme;
use spidair_tui::app::{App, UiRequest};
use spidair_tui::panel::browser::{BrowserBadge, PauseReason, ViewEvent};
use spidair_tui::panel::browser_feed::BrowserFeed;
use spidair_tui::panel::image::ImageMode;
use spidair_tui::panel::settings::PanelSettings;

const WIDTH: u16 = 100;
const HEIGHT: u16 = 30;

struct Fixture {
    app: App,
    events: Sender<ViewEvent>,
}

/// The app with a fake feed; `auto_open` is the `panel.autoOpenBrowser` setting. Low motion: nothing animates.
fn fixture(auto_open: bool) -> Fixture {
    let (events, rx) = mpsc::channel();
    let (cmd_tx, _commands) = tokio::sync::mpsc::unbounded_channel();
    let settings = PanelSettings::new(60, ImageMode::On, auto_open)
        .expect("settings")
        .with_low_motion(true)
        .with_browser_tab(true);
    let mut app = App::new(Theme::default())
        .with_browser_feed(BrowserFeed::from_channels(rx, cmd_tx))
        .with_panel_settings(settings);
    leave_welcome(&mut app);
    Fixture { app, events }
}

fn hello(driving: bool) -> ViewEvent {
    ViewEvent::Hello {
        protocol: 2,
        driving,
        tab_id: Some(7),
        reason: None,
    }
}

fn frame(seq: u64) -> ViewEvent {
    ViewEvent::Frame(Frame {
        seq,
        tab_id: 7,
        url: "https://example.test/".to_owned(),
        title: "example".to_owned(),
        ts: 0,
        width: 1,
        height: 1,
        css_width: Some(1280),
        css_height: Some(800),
        jpeg: Vec::new(),
    })
}

fn status(driving: bool, reason: Option<PauseReason>) -> ViewEvent {
    ViewEvent::Status {
        driving,
        tab_id: Some(7),
        reason,
    }
}

/// Applies the events on the fake stream, ticks, and draws once (the event loop draws after each batch).
fn deliver(f: &mut Fixture, events: Vec<ViewEvent>) {
    for event in events {
        f.events.send(event).expect("feed open");
    }
    f.app.tick(Instant::now());
    draw(&mut f.app);
}

fn draw(app: &mut App) -> Vec<String> {
    let buf = draw_buffer(app);
    (0..HEIGHT)
        .map(|y| (0..WIDTH).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect()
}

/// The screen at 200 columns: every tab icon of the strip is on it, the Browser tab's last one included.
fn draw_wide(app: &mut App) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(200, HEIGHT)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    let buf = term.backend().buffer().clone();
    (0..HEIGHT)
        .map(|y| (0..200).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect()
}

fn draw_buffer(app: &mut App) -> ratatui::buffer::Buffer {
    let mut term = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

/// One running subagent: the Agents view has content, so the side column is drawn with Agents as its current tab.
fn one_run() -> RunNode {
    RunNode {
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
    }
}

fn alt(c: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT))
}

#[test]
fn the_stream_starting_with_auto_open_selects_the_browser_tab() {
    let mut f = fixture(true);
    assert_eq!(f.app.side().current_id(), Some("agents"), "the Agents tab at start");
    deliver(&mut f, vec![hello(true)]);
    assert_eq!(f.app.side().current_id(), Some("browser"));
    assert!(!f.app.side().is_unseen("browser"), "no dot on the tab that is current");
}

#[test]
fn the_stream_starting_with_auto_open_off_leaves_the_tab_and_marks_it_with_a_dot_once_a_page_arrives() {
    let mut f = fixture(false);
    deliver(&mut f, vec![hello(false)]);
    assert_eq!(
        f.app.side().current_id(),
        Some("agents"),
        "auto-open off: the tab is not selected"
    );
    assert!(
        !f.app.side().is_unseen("browser"),
        "a bare connect is not unseen: no page yet"
    );
    deliver(&mut f, vec![frame(1)]);
    assert!(
        f.app.side().is_unseen("browser"),
        "a page arrived: the tab gets its dot"
    );
    assert!(
        !f.app.browser().expect("browser view").shown(),
        "no column without the operator's pin"
    );
}

#[test]
fn a_page_that_arrives_while_another_tab_is_current_shows_the_dot_until_the_tab_is_selected() {
    let mut f = fixture(true);
    f.app.handle_ui(UiRequest::SetRuns(vec![one_run()]), Instant::now());
    draw(&mut f.app);
    assert_eq!(f.app.side().current_id(), Some("agents"));

    deliver(&mut f, vec![hello(false)]);
    assert_eq!(
        f.app.side().current_id(),
        Some("agents"),
        "quiet start: the tab is not selected"
    );
    assert!(!f.app.side().is_unseen("browser"), "a bare hello is not unseen");
    deliver(&mut f, vec![frame(1)]);
    assert!(f.app.side().is_unseen("browser"), "the page arrived: unseen");
    let rows = draw_wide(&mut f.app);
    assert!(
        rows[0].chars().skip(60).any(|c| c == '•'),
        "the Browser icon carries the dot: {:?}",
        rows[0]
    );

    f.app.handle_terminal(alt('9'), Instant::now());
    assert_eq!(f.app.side().current_id(), Some("browser"));
    assert!(!f.app.side().is_unseen("browser"), "selecting the tab clears its dot");
    let rows = draw(&mut f.app);
    assert!(
        !rows[0].chars().skip(60).any(|c| c == '•'),
        "no dot once selected: {:?}",
        rows[0]
    );
}

/// The browser view's badge state, read through the app (the side tabs read the same state for the Browser tab's dot).
fn badge_of(f: &mut Fixture) -> BrowserBadge {
    f.app.browser().expect("browser view").badge()
}

#[test]
fn driving_marks_the_tab_while_it_is_not_current_until_it_is_opened() {
    let mut f = fixture(false);
    f.app.handle_ui(UiRequest::SetRuns(vec![one_run()]), Instant::now());
    deliver(&mut f, vec![hello(true)]);
    assert_eq!(
        f.app.side().current_id(),
        Some("agents"),
        "auto-open off: the tab is not selected"
    );
    assert_eq!(badge_of(&mut f), BrowserBadge::Driving);
    assert!(
        f.app.side().is_unseen("browser"),
        "driving: the Browser tab carries the dot"
    );
    let rows = draw_wide(&mut f.app);
    assert!(
        rows[0].chars().skip(60).any(|c| c == '•'),
        "the dot is drawn on the Browser icon: {:?}",
        rows[0]
    );

    f.app.handle_terminal(alt('9'), Instant::now());
    assert!(!f.app.side().is_unseen("browser"), "opening the tab clears the dot");
    f.app.handle_terminal(alt('1'), Instant::now());
    f.app.tick(Instant::now());
    assert!(
        f.app.side().is_unseen("browser"),
        "still driving: the dot comes back once the tab is left"
    );
}

#[test]
fn takeover_opens_the_tab_and_marks_it_when_the_operator_leaves_it() {
    let mut f = fixture(false);
    f.app.handle_ui(UiRequest::SetRuns(vec![one_run()]), Instant::now());
    deliver(&mut f, vec![hello(true)]);
    f.app.handle_terminal(alt('9'), Instant::now());
    f.app.handle_terminal(alt('1'), Instant::now());
    assert_eq!(f.app.side().current_id(), Some("agents"));
    // The operator takes control: the column shows, so the tab is selected and carries no dot.
    deliver(&mut f, vec![status(false, Some(PauseReason::User))]);
    assert_eq!(badge_of(&mut f), BrowserBadge::Takeover);
    assert_eq!(f.app.side().current_id(), Some("browser"), "takeover shows the column");
    assert!(!f.app.side().is_unseen("browser"), "the tab is current: no dot");
    // The operator goes to Agents during the takeover: the tab takes its dot.
    f.app.handle_terminal(alt('1'), Instant::now());
    f.app.tick(Instant::now());
    assert!(
        f.app.side().is_unseen("browser"),
        "takeover: the Browser tab carries the dot"
    );
}

#[test]
fn stopped_and_idle_mark_nothing_once_the_tab_was_opened() {
    let mut f = fixture(false);
    f.app.handle_ui(UiRequest::SetRuns(vec![one_run()]), Instant::now());
    deliver(&mut f, vec![hello(true)]);
    f.app.handle_terminal(alt('9'), Instant::now());
    assert_eq!(f.app.side().current_id(), Some("browser"));
    assert!(!f.app.side().is_unseen("browser"), "opened: the dot is cleared");
    f.app.handle_terminal(alt('1'), Instant::now());
    assert_eq!(f.app.side().current_id(), Some("agents"));
    deliver(&mut f, vec![status(false, Some(PauseReason::Stop))]);
    assert_eq!(badge_of(&mut f), BrowserBadge::Stopped);
    assert!(!f.app.side().is_unseen("browser"), "stopped: no dot");
    deliver(&mut f, vec![status(false, None)]);
    assert_eq!(badge_of(&mut f), BrowserBadge::None);
    assert!(
        !f.app.side().is_unseen("browser"),
        "no driving, no takeover, no stop: no dot"
    );
}

/// The header row's underlined cells: a loading view's mark in the strip (the shimmer underline).
fn underlined_in_header(app: &mut App) -> Vec<u16> {
    let buf = draw_buffer(app);
    (0..WIDTH)
        .filter(|&x| buf[(x, 0)].modifier.contains(Modifier::UNDERLINED))
        .collect()
}

#[test]
fn the_browser_icon_has_no_loading_underline_while_the_stream_waits_for_a_frame() {
    // A stream that started with no frame and no navigation in flight shows the idle hint. The strip's icon must not get
    // the white bar under it: the other tabs have none while they are idle.
    let mut f = fixture(true);
    f.app.handle_ui(UiRequest::SetRuns(vec![one_run()]), Instant::now());
    deliver(&mut f, vec![hello(true)]);
    assert_eq!(f.app.side().current_id(), Some("browser"));
    assert!(
        underlined_in_header(&mut f.app).is_empty(),
        "no underline under the Browser icon in the header row"
    );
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
