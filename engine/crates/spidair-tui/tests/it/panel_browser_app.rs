//! The browser column in the app, driven by a fake stream: the feed is built with `BrowserFeed::from_channels`, so the
//! test sends crate event values and reads the stop command, with no socket. Covers the column opening only while the
//! agent drives (`hello` or `status` with `driving: true`, auto-open on and off), closing on `status` `driving: false`
//! (the feed stays connected, the kitty image is deleted), reopening on a later `driving: true`, the newest frame on
//! screen, captions, the driving badge, the stop key, the element picker, the end of the stream, the viewer and the browser never sharing
//! the column, and the draw budget.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use std::io::Cursor;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use image::{ImageFormat, Rgb, RgbImage};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use spidair_browser_view::{Direction, KeyAction, MouseAction, ViewInput};
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand};
use spidair_tui::panel::browser::{BrowserBadge, CaptionPhase, Focus, Frame, PauseReason, ViewEvent, viewport_for};
use spidair_tui::panel::browser_feed::{BrowserFeed, BrowserRequest, FeedCommand};
use spidair_tui::panel::cell::FALLBACK;
use spidair_tui::panel::image::{Caps, ImageMode};
use spidair_tui::panel::settings::PanelSettings;
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message};
use tokio::sync::mpsc::UnboundedReceiver;

/// The Diagrams view's viewer of `app`: the diagrams the session opened and the shown one.
#[expect(clippy::expect_used, reason = "test helper: the app always has its Diagrams view")]
fn viewer(app: &App) -> &spidair_tui::panel::viewer::Viewer {
    app.diagrams().expect("diagrams view").viewer()
}

const WIDTH: u16 = 120;
const HEIGHT: u16 = 30;
/// First body column of the side panel (its divider is the column before) on a `WIDTH`-column screen at the default
/// 28 percent width.
const COLUMN_X: u16 = WIDTH - 32;
/// The first image row of the column (row 0 is the header, row 1 its rule, row 2 the view's header).
const BODY_TOP: u16 = 3;
const FLOW: &str = "```mermaid\nflowchart TD\n  A[Start run] --> B[Done]\n```\n";

/// The app with a fake feed; `auto_open` is the `panel.autoOpenBrowser` setting. The viewport commands the feed got are
/// kept in `sizes` (see [`sent`]), so the exact-command checks read only the other commands.
struct Fixture {
    app: App,
    events: Sender<ViewEvent>,
    commands: UnboundedReceiver<FeedCommand>,
    /// The `(width, height, scale)` of each viewport command, in order.
    sizes: Vec<(u32, u32, u32)>,
}

fn fixture(auto_open: bool) -> Fixture {
    fixture_with(
        auto_open,
        Some(Caps {
            kitty: false,
            sixel: false,
            color: true,
            truecolor: true,
        }),
    )
}

/// The app with a fake feed; `caps` is the terminal the browser column draws on (`None`: the app probes it, which
/// the tests do not run).
fn fixture_with(auto_open: bool, caps: Option<Caps>) -> Fixture {
    let (events, rx) = mpsc::channel();
    let (cmd_tx, commands) = tokio::sync::mpsc::unbounded_channel();
    let settings = PanelSettings::new(60, ImageMode::On, auto_open)
        .expect("settings")
        .with_low_motion(true)
        .with_browser_tab(true);
    let mut app = App::new(Theme::default());
    if let Some(caps) = caps {
        app = app.with_browser_caps(caps);
    }
    let app = app
        .with_browser_feed(BrowserFeed::from_channels(rx, cmd_tx))
        .with_panel_settings(settings);
    Fixture {
        app,
        events,
        commands,
        sizes: Vec::new(),
    }
}

/// A solid JPEG of `colour`, as the crate's frame carries it.
fn jpeg(colour: [u8; 3]) -> Vec<u8> {
    let img = RgbImage::from_pixel(32, 32, Rgb(colour));
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, ImageFormat::Jpeg)
        .expect("encode test frame");
    out.into_inner()
}

fn hello(driving: bool) -> ViewEvent {
    ViewEvent::Hello {
        protocol: 2,
        driving,
        tab_id: Some(7),
        reason: None,
    }
}

fn frame(seq: u64, colour: [u8; 3]) -> ViewEvent {
    ViewEvent::Frame(Frame {
        seq,
        tab_id: 7,
        url: "https://example.test/shop".to_owned(),
        title: "Shop".to_owned(),
        ts: 1_000 + seq,
        width: 32,
        height: 32,
        css_width: None,
        css_height: None,
        jpeg: jpeg(colour),
    })
}

fn caption(phase: CaptionPhase, text: &str) -> ViewEvent {
    ViewEvent::Caption {
        tab_id: Some(7),
        phase,
        text: text.to_owned(),
    }
}

fn status(driving: bool) -> ViewEvent {
    ViewEvent::Status {
        driving,
        tab_id: Some(7),
        reason: None,
    }
}

/// A colour per frame number: distinct, so a test can tell frames apart.
fn colour(i: u64) -> [u8; 3] {
    let step = u8::try_from(i * 9 % 256).unwrap_or(0);
    [step, 255 - step, 120]
}

/// Draws `app` on the test screen and returns the buffer.
fn buffer(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

/// The screen rows, trailing blanks trimmed.
fn screen(app: &mut App) -> Vec<String> {
    let buf = buffer(app, WIDTH, HEIGHT);
    (0..HEIGHT)
        .map(|y| {
            let row: String = (0..WIDTH).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

/// The side panel shows the Browser tab: its header row names it.
fn browser_tab_drawn(app: &mut App) -> bool {
    screen(app).first().is_some_and(|row| row.contains("Browser"))
}

/// Columns of the wide terminal [`header_has`] reads: the seven-icon strip leaves the left part of the header little
/// room on a narrower screen.
const WIDE: u16 = 200;

/// The screen rows of a wide terminal: the side panel's header keeps its meta (the host, the driving marker) there.
fn wide_screen(app: &mut App) -> Vec<String> {
    let buf = buffer(app, WIDE, HEIGHT);
    (0..HEIGHT)
        .map(|y| {
            let row: String = (0..WIDE).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

/// The side panel's header (the first row of the wide screen) has `text`.
fn header_has(app: &mut App, text: &str) -> bool {
    wide_screen(app).first().is_some_and(|row| row.contains(text))
}

fn on_screen(app: &mut App, text: &str) -> bool {
    screen(app).iter().any(|row| row.contains(text))
}

/// Ticks and draws until the top-left image cell of the column shows `want` (within JPEG error), or fails.
fn settle_on(app: &mut App, want: [u8; 3]) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        app.tick(Instant::now());
        let buf = buffer(app, WIDTH, HEIGHT);
        if let Color::Rgb(r, g, b) = buf[(COLUMN_X, BODY_TOP)].fg
            && near((r, g, b), want)
        {
            return;
        }
        assert!(Instant::now() < deadline, "frame {want:?} never shown");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn near(got: (u8, u8, u8), want: [u8; 3]) -> bool {
    let d = |a: u8, b: u8| a.abs_diff(b) <= 12;
    d(got.0, want[0]) && d(got.1, want[1]) && d(got.2, want[2])
}

fn press_ctrl(app: &mut App, c: char) -> Option<AppCommand> {
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)),
        Instant::now(),
    )
}

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), Instant::now())
}

/// Applies the events on the fake stream and one tick.
fn deliver(f: &mut Fixture, events: Vec<ViewEvent>) {
    for event in events {
        f.events.send(event).expect("feed open");
    }
    f.app.tick(Instant::now());
    // The event loop draws after each batch: the side column (and so the Browser tab) is the drawn one.
    buffer(&mut f.app, WIDTH, HEIGHT);
}

#[test]
fn hello_driving_opens_the_column_when_auto_open_is_on() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true)]);
    assert!(f.app.browser().expect("browser view").shown());
    assert!(browser_tab_drawn(&mut f.app));
}

#[test]
fn hello_without_driving_keeps_the_column_closed() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(false)]);
    assert!(
        f.app.browser().expect("browser view").is_active(),
        "the stream is active"
    );
    assert!(!f.app.browser().expect("browser view").shown());
    assert!(!browser_tab_drawn(&mut f.app));
}

#[test]
fn hello_leaves_the_column_closed_when_auto_open_is_off() {
    let mut f = fixture(false);
    deliver(&mut f, vec![hello(true)]);
    assert!(
        f.app.browser().expect("browser view").is_active(),
        "the stream is active"
    );
    assert!(!f.app.browser().expect("browser view").shown());
    assert!(!browser_tab_drawn(&mut f.app));
}

#[test]
fn status_driving_opens_the_column_after_a_quiet_hello() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(false)]);
    assert!(!f.app.browser().expect("browser view").shown());
    deliver(&mut f, vec![status(true)]);
    assert!(f.app.browser().expect("browser view").shown());
    assert!(browser_tab_drawn(&mut f.app));
}

#[test]
fn status_driving_does_not_open_the_column_when_auto_open_is_off() {
    let mut f = fixture(false);
    deliver(&mut f, vec![hello(false), status(true)]);
    assert!(f.app.browser().expect("browser view").is_driving());
    assert!(!f.app.browser().expect("browser view").shown());
}

#[test]
fn status_not_driving_closes_the_column_and_keeps_the_feed() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    assert!(f.app.browser().expect("browser view").shown());
    deliver(&mut f, vec![status(false)]);
    assert!(
        !f.app.browser().expect("browser view").shown(),
        "driving stopped: the column closes"
    );
    assert!(
        f.app.browser().expect("browser view").is_active(),
        "the feed stays connected"
    );
    assert!(!on_screen(&mut f.app, "Shop"), "no column on screen");
    assert!(next(&mut f).is_none(), "closing sends no stop");
}

#[test]
fn status_not_driving_queues_the_kitty_delete() {
    let mut f = kitty_fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    let id = kitty_transmitted(&mut f.app);
    deliver(&mut f, vec![status(false)]);
    assert!(delete_queued(&mut f.app, &id), "the closed column removes its image");
    assert!(!delete_queued(&mut f.app, &id), "and only once");
    assert!(f.app.browser().expect("browser view").is_active());
}

#[test]
fn driving_again_reopens_the_column_and_transmits_the_frame() {
    let mut f = kitty_fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    let _ = kitty_transmitted(&mut f.app);
    deliver(&mut f, vec![status(false)]);
    assert!(!f.app.browser().expect("browser view").shown());
    // The frame in between closes the column on screen: its image is deleted, so the reopen transmits it again.
    let _ = buffer(&mut f.app, WIDTH, HEIGHT);
    deliver(&mut f, vec![status(true)]);
    assert!(
        f.app.browser().expect("browser view").shown(),
        "a later driving true reopens the column"
    );
    let _ = kitty_transmitted(&mut f.app);
}

#[test]
fn newest_frame_is_on_screen_after_a_burst() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    settle_on(&mut f.app, colour(1));
    let burst = (2..=30).map(|i| frame(i, colour(i))).collect();
    deliver(&mut f, burst);
    settle_on(&mut f.app, colour(30));
    assert_eq!(
        f.app.browser().expect("browser view").url(),
        "https://example.test/shop"
    );
    // The header gives the URL's host up to the strip of nine tabs (Settings is the ninth); the tab's title stays.
    assert!(
        header_has(&mut f.app, "Browser"),
        "the Browser tab's title in the header"
    );
}

#[test]
fn caption_start_shows_and_end_clears() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    deliver(&mut f, vec![caption(CaptionPhase::Start, "agent is clicking #buy")]);
    assert_eq!(
        f.app.browser().expect("browser view").caption(),
        Some("agent is clicking #buy")
    );
    assert!(on_screen(&mut f.app, "agent is clicking #buy"));
    deliver(&mut f, vec![caption(CaptionPhase::End, "")]);
    assert_eq!(f.app.browser().expect("browser view").caption(), None);
    assert!(!on_screen(&mut f.app, "agent is clicking"));
}

#[test]
fn driving_badge_follows_hello_and_status_and_the_header_has_no_driving_text() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true)]);
    assert_eq!(f.app.browser().expect("browser view").badge(), BrowserBadge::Driving);
    assert!(!on_screen(&mut f.app, "driving"), "the header carries no driving text");
    deliver(&mut f, vec![status(false)]);
    assert!(!f.app.browser().expect("browser view").is_driving());
    assert_eq!(f.app.browser().expect("browser view").badge(), BrowserBadge::None);
    deliver(&mut f, vec![status(true)]);
    assert!(f.app.browser().expect("browser view").is_driving());
    assert_eq!(f.app.browser().expect("browser view").badge(), BrowserBadge::Driving);
}

#[test]
fn stop_key_sends_one_stop_and_the_column_closes_when_the_stream_ends() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    assert_eq!(press_ctrl(&mut f.app, 'x'), None, "stop is not an agent command");
    assert_eq!(next(&mut f), Some(FeedCommand::Stop));
    // A second press while the stop is in flight sends nothing more.
    press_ctrl(&mut f.app, 'x');
    assert!(next(&mut f).is_none(), "exactly one stop");
    // The column stays until the stream ends.
    assert!(f.app.browser().expect("browser view").shown());
    // The server closes the stream: the column closes and the stop key is no longer taken.
    drop(f.events);
    f.app.tick(Instant::now());
    assert!(!f.app.browser().expect("browser view").is_active());
    assert!(!browser_tab_drawn(&mut f.app));
    press_ctrl(&mut f.app, 'x');
    assert!(f.commands.try_recv().is_err(), "no stop after the end");
}

#[test]
fn stop_key_without_a_visible_column_is_not_taken() {
    let mut f = fixture(false);
    deliver(&mut f, vec![hello(false)]);
    press_ctrl(&mut f.app, 'x');
    assert!(next(&mut f).is_none(), "closed column: no stop sent");
}

#[test]
fn diagrams_and_browser_take_turns_in_one_column() {
    let mut f = fixture(true);
    let msg = AssistantMessage {
        content: vec![ContentBlock::text(FLOW)],
        ..AssistantMessage::default()
    };
    f.app.handle_agent(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(msg)),
        },
        Instant::now(),
    );
    // The finished message opened its diagram: the Diagrams tab is current.
    assert!(viewer(&f.app).is_open());
    assert!(!browser_tab_drawn(&mut f.app));
    // The driving stream selects the Browser tab (auto-open).
    deliver(&mut f, vec![hello(true)]);
    assert!(browser_tab_drawn(&mut f.app));

    // Click the placeholder: the Diagrams tab takes the column, the browser stream goes on.
    let row = screen(&mut f.app)
        .iter()
        .position(|r| r.contains("◆ diagram:"))
        .expect("placeholder row");
    let click = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 2,
        row: u16::try_from(row).unwrap_or(u16::MAX),
        modifiers: KeyModifiers::NONE,
    });
    f.app.handle_terminal(click, Instant::now());
    let shown = screen(&mut f.app);
    assert!(
        shown.iter().any(|r| r.contains("Start run") && !r.contains("◆")),
        "diagrams tab: {shown:#?}"
    );
    assert!(!browser_tab_drawn(&mut f.app), "one tab at a time");
    assert!(
        f.app.browser().expect("browser view").shown(),
        "the stream is not stopped by the diagram tab"
    );
    assert!(next(&mut f).is_none());

    // alt+9 brings the browser tab back.
    let alt_three = Event::Key(KeyEvent::new(KeyCode::Char('9'), KeyModifiers::ALT));
    f.app.handle_terminal(alt_three, Instant::now());
    assert!(browser_tab_drawn(&mut f.app));
}

/// The time `f` takes on this thread, as CPU time where the platform has the thread clock. The wall clock also counts
/// the other tests of the process that share the CPU: under a full parallel run a 5 ms draw took 240 ms.
#[cfg(unix)]
fn thread_time(f: impl FnOnce()) -> Duration {
    let cpu = || {
        Duration::from(nix::time::clock_gettime(nix::time::ClockId::CLOCK_THREAD_CPUTIME_ID).expect("thread CPU clock"))
    };
    let before = cpu();
    f();
    cpu().saturating_sub(before)
}

#[cfg(not(unix))]
fn thread_time(f: impl FnOnce()) -> Duration {
    let started = Instant::now();
    f();
    started.elapsed()
}

/// A solid-colour JPEG frame of `width` by `height`, as the stream delivers it.
fn solid_frame(width: u32, height: u32, seq: u64) -> ViewEvent {
    let img = RgbImage::from_pixel(width, height, Rgb([30, 90, 200]));
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, ImageFormat::Jpeg)
        .expect("encode");
    ViewEvent::Frame(Frame {
        seq,
        tab_id: 7,
        url: "https://example.test/".to_owned(),
        title: "Frame".to_owned(),
        ts: seq,
        width,
        height,
        css_width: None,
        css_height: None,
        jpeg: out.into_inner(),
    })
}

/// The draw times of the app's screen, thirty of them, each on this thread's CPU clock.
fn draw_times(app: &mut App) -> Vec<Duration> {
    let mut term = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    (0..30)
        .map(|_| {
            thread_time(|| {
                term.draw(|fr| app.draw(fr)).expect("draw");
            })
        })
        .collect()
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort_unstable();
    times[times.len() / 2]
}

#[test]
fn draw_with_a_full_hd_frame_stays_under_the_frame_budget() {
    let _timing = crate::timing_lock();
    // The same screen with a tiny frame is the baseline of this machine in this run: a slow CPU slows both draws, so
    // the budget is a multiple of it, not a wall-clock number. A full-HD decode or resize on the UI thread still costs
    // far more than that multiple.
    let mut small = fixture(true);
    deliver(&mut small, vec![hello(true), solid_frame(64, 36, 1)]);
    settle_on(&mut small.app, [30, 90, 200]);
    let baseline = median(draw_times(&mut small.app)[1..].to_vec());

    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), solid_frame(1920, 1080, 1)]);
    settle_on(&mut f.app, [30, 90, 200]);
    let mut times = draw_times(&mut f.app);
    // The first draw through a fresh terminal is the warm-up: the buffers, the image caches and the allocator's own
    // setup land in it, and the budget is about the frames that follow.
    let warm_up = times.remove(0);
    let worst = times.iter().copied().max().unwrap_or_default();
    // Release: the 16.6 ms frame budget. Debug and coverage builds (on any CPU): at most ten baseline draws.
    let bound = if cfg!(debug_assertions) {
        baseline.saturating_mul(10)
    } else {
        Duration::from_millis(16)
    };
    assert!(
        worst < bound,
        "worst draw {worst:?}, bound {bound:?} (baseline {baseline:?} with a 64x36 frame; warm-up, not counted: {warm_up:?}) of {times:?}"
    );
}

/// The app with a fake feed on a terminal with kitty graphics (the browser column draws kitty images).
fn kitty_fixture(auto_open: bool) -> Fixture {
    fixture_with(
        auto_open,
        Some(Caps {
            kitty: true,
            sixel: false,
            color: true,
            truecolor: true,
        }),
    )
}

/// Draws until the column transmits its image; returns the kitty image id. The escapes are taken from the app.
fn kitty_transmitted(app: &mut App) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut seen = String::new();
    while !seen.contains("a=t,") {
        assert!(Instant::now() < deadline, "no kitty transmit");
        app.tick(Instant::now());
        let _ = buffer(app, WIDTH, HEIGHT);
        if let Some(bytes) = app.take_kitty_write() {
            seen.push_str(&String::from_utf8(bytes).expect("utf-8 escapes"));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let transmit = seen.find("a=t,").expect("a transmit");
    let at = seen[transmit..].find("i=").expect("an image id") + transmit + 2;
    let end = seen[at..].find([',', ';']).expect("id end") + at;
    seen[at..end].to_owned()
}

/// The stop-or-hide write of `id`: exactly one delete for it in the bytes the app queued after the last draw.
fn delete_queued(app: &mut App, id: &str) -> bool {
    let _ = buffer(app, WIDTH, HEIGHT);
    let text = app
        .take_kitty_write()
        .map(|b| String::from_utf8(b).expect("utf-8 escapes"))
        .unwrap_or_default();
    let delete = format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\");
    assert!(text.matches("a=d,").count() <= 1, "at most one delete: {text:.120}");
    text.matches(&delete).count() == 1
}

#[test]
fn stop_key_then_stream_end_queues_the_delete_once() {
    let mut f = kitty_fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    let id = kitty_transmitted(&mut f.app);
    assert_eq!(press_ctrl(&mut f.app, 'x'), None);
    assert_eq!(next(&mut f), Some(FeedCommand::Stop));
    // Ctrl+X alone keeps the column: the delete waits for the stream's end.
    assert!(
        !delete_queued(&mut f.app, &id),
        "no delete while the column still shows"
    );
    // The server answers the stop by ending the stream.
    drop(f.events);
    f.app.tick(Instant::now());
    assert!(!f.app.browser().expect("browser view").shown());
    assert!(delete_queued(&mut f.app, &id), "the stream end removes the drawn image");
    assert!(!delete_queued(&mut f.app, &id), "and only once");
}

#[test]
fn stream_end_queues_the_delete() {
    let mut f = kitty_fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    let id = kitty_transmitted(&mut f.app);
    drop(f.events);
    f.app.tick(Instant::now());
    assert!(delete_queued(&mut f.app, &id));
}

#[test]
fn viewer_taking_the_column_queues_the_delete() {
    let mut f = kitty_fixture(true);
    let msg = AssistantMessage {
        content: vec![ContentBlock::text(FLOW)],
        ..AssistantMessage::default()
    };
    f.app.handle_agent(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(msg)),
        },
        Instant::now(),
    );
    // The finished message opened its diagram in the viewer; close it so the click below opens it again.
    let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    f.app.handle_terminal(esc, Instant::now());
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    let id = kitty_transmitted(&mut f.app);
    let row = screen(&mut f.app)
        .iter()
        .position(|r| r.contains("◆ diagram:"))
        .expect("placeholder row");
    let click = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 2,
        row: u16::try_from(row).unwrap_or(u16::MAX),
        modifiers: KeyModifiers::NONE,
    });
    f.app.handle_terminal(click, Instant::now());
    assert!(delete_queued(&mut f.app, &id), "the viewer hides the browser image");
}

#[test]
fn browser_caps_preset_plans_halfblock_without_a_probe() {
    // `images: auto` on a terminal with no preset draws text (no colour is known without a probe). The preset says
    // the terminal has colour, so the column draws half blocks, and no kitty bytes are queued.
    let (events, rx) = mpsc::channel();
    let (cmd_tx, commands) = tokio::sync::mpsc::unbounded_channel();
    let settings = PanelSettings::new(60, ImageMode::Auto, true)
        .expect("settings")
        .with_browser_tab(true);
    let app = App::new(Theme::default())
        .with_browser_caps(Caps {
            kitty: false,
            sixel: false,
            color: true,
            truecolor: true,
        })
        .with_browser_feed(BrowserFeed::from_channels(rx, cmd_tx))
        .with_panel_settings(settings);
    let mut f = Fixture {
        app,
        events,
        commands,
        sizes: Vec::new(),
    };
    f.app.detect_terminal();
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    settle_on(&mut f.app, colour(1));
    assert!(
        f.app.take_kitty_write().is_none(),
        "half blocks write through the buffer only"
    );
}

/// An app with no feed mounted, auto-open on, drawing on a terminal with the default caps (no probe).
fn unmounted_app() -> App {
    // Low motion: a view switch is at once (no slide), so the drawn body is the new view's at the first draw.
    let settings = PanelSettings::new(60, ImageMode::On, true)
        .expect("settings")
        .with_low_motion(true)
        .with_browser_tab(true);
    App::new(Theme::default())
        .with_browser_caps(Caps::default())
        .with_panel_settings(settings)
}

/// A fake feed for the browser tool's `open`: the sender of its events and the receiver of its commands.
fn tool_feed() -> (Sender<ViewEvent>, BrowserFeed, UnboundedReceiver<FeedCommand>) {
    let (events, rx) = mpsc::channel();
    let (cmd_tx, commands) = tokio::sync::mpsc::unbounded_channel();
    (events, BrowserFeed::from_channels(rx, cmd_tx), commands)
}

#[test]
fn browser_tool_open_mounts_the_feed_and_the_column_follows_driving() {
    let mut app = unmounted_app();
    assert_eq!(
        app.browser_request(BrowserRequest::Status),
        "The browser view is not connected."
    );
    let (events, feed, _commands) = tool_feed();
    let answer = app.browser_request(BrowserRequest::Open(feed));
    assert!(answer.contains("waits for the stream"), "{answer}");
    events.send(hello(false)).expect("feed open");
    app.tick(Instant::now());
    // The tool's open pins the view: the column shows with the stream, driving or not.
    assert!(
        app.browser().expect("browser view").shown(),
        "a pinned view shows its column without driving"
    );
    assert!(browser_tab_drawn(&mut app));
    assert!(app.browser_request(BrowserRequest::Status).contains("not driving"));
    events.send(status(true)).expect("feed open");
    app.tick(Instant::now());
    assert!(
        app.browser().expect("browser view").shown(),
        "the column is in the side panel"
    );
    assert!(browser_tab_drawn(&mut app));
    assert!(
        app.browser_request(BrowserRequest::Status)
            .contains("open in the side panel")
    );
}

#[test]
fn browser_tool_close_removes_the_column_and_keeps_the_agent_running() {
    let mut app = unmounted_app();
    let (events, feed, mut commands) = tool_feed();
    app.browser_request(BrowserRequest::Open(feed));
    events.send(hello(true)).expect("feed open");
    events.send(frame(1, colour(1))).expect("feed open");
    app.tick(Instant::now());
    assert!(app.browser().expect("browser view").shown());
    assert_eq!(
        app.browser_request(BrowserRequest::Close),
        "The browser view is closed. The agent and the browser daemon keep running."
    );
    app.tick(Instant::now());
    assert!(!app.browser().expect("browser view").shown(), "the column is gone");
    assert!(
        !app.browser().expect("browser view").is_active(),
        "the view session is ended"
    );
    assert!(!on_screen(&mut app, "Shop"), "no column on screen");
    assert!(commands.try_recv().is_err(), "closing sends no stop to the agent");
    assert_eq!(
        app.browser_request(BrowserRequest::Close),
        "The browser view was not open."
    );
    assert_eq!(
        app.browser_request(BrowserRequest::Status),
        "The browser view is not connected."
    );
}

#[test]
fn browser_tool_open_again_replaces_the_feed() {
    let mut app = unmounted_app();
    let (_old_events, old, _old_commands) = tool_feed();
    app.browser_request(BrowserRequest::Open(old));
    let (events, feed, _commands) = tool_feed();
    app.browser_request(BrowserRequest::Open(feed));
    events.send(hello(true)).expect("feed open");
    app.tick(Instant::now());
    assert!(
        app.browser().expect("browser view").shown(),
        "the new feed drives the column"
    );
}

fn hello_with(driving: bool, reason: Option<PauseReason>) -> ViewEvent {
    ViewEvent::Hello {
        protocol: 2,
        driving,
        tab_id: Some(7),
        reason,
    }
}

fn paused(reason: PauseReason) -> ViewEvent {
    ViewEvent::Status {
        driving: false,
        tab_id: Some(7),
        reason: Some(reason),
    }
}

/// The screen row of the column's header (the URL line): the side panel's header is row 0, its rule row 1, the view's
/// header below them.
fn header_row(_app: &mut App) -> u16 {
    2
}

fn mouse_event(kind: MouseEventKind, column: u16, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

/// The next command the feed got that is not a viewport (those go to `f.sizes`); `None` when the feed has none waiting.
fn next(f: &mut Fixture) -> Option<FeedCommand> {
    while let Ok(command) = f.commands.try_recv() {
        match command {
            FeedCommand::Viewport { width, height, scale } => f.sizes.push((width, height, scale)),
            other => return Some(other),
        }
    }
    None
}

/// Every command the feed got so far, in order, without the viewports (see [`sizes`]).
fn sent(f: &mut Fixture) -> Vec<FeedCommand> {
    let mut out = Vec::new();
    while let Some(command) = next(f) {
        out.push(command);
    }
    out
}

/// The viewports the feed got since the last call, as `(width, height, scale)`.
fn sizes(f: &mut Fixture) -> Vec<(u32, u32, u32)> {
    sent(f);
    std::mem::take(&mut f.sizes)
}

#[test]
fn a_click_in_the_picture_and_the_keys_after_it_reach_the_feed_with_ids() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    let picture_top = header_row(&mut f.app) + 1;
    f.app.handle_terminal(
        mouse_event(MouseEventKind::Down(MouseButton::Left), COLUMN_X, picture_top),
        Instant::now(),
    );
    let got = sent(&mut f);
    assert!(
        matches!(
            got.as_slice(),
            [FeedCommand::Input {
                id: 1,
                input: ViewInput::Mouse {
                    action: MouseAction::Down,
                    ..
                }
            }]
        ),
        "{got:?}"
    );
    press(&mut f.app, KeyCode::Char('a'));
    assert_eq!(
        sent(&mut f),
        vec![FeedCommand::Input {
            id: 2,
            input: ViewInput::Key {
                action: KeyAction::Press,
                key: "a".to_owned(),
                text: Some("a".to_owned()),
                modifiers: 0,
            },
        }]
    );
    assert_eq!(
        f.app.editor_mut().text(),
        "",
        "the focused view takes the key, not the prompt"
    );
}

#[test]
fn esc_releases_the_view_and_the_prompt_gets_the_keys_again() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    let picture_top = header_row(&mut f.app) + 1;
    f.app.handle_terminal(
        mouse_event(MouseEventKind::Down(MouseButton::Left), COLUMN_X, picture_top),
        Instant::now(),
    );
    sent(&mut f);
    press(&mut f.app, KeyCode::Esc);
    assert!(sent(&mut f).is_empty(), "Esc is not sent to the page");
    press(&mut f.app, KeyCode::Char('b'));
    assert_eq!(sent(&mut f), Vec::new());
    assert_eq!(f.app.editor_mut().text(), "b", "the prompt has the key after Esc");
}

#[test]
fn f6_focuses_the_url_line_and_enter_navigates_through_the_feed() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    press(&mut f.app, KeyCode::F(6));
    // Replace the URL: back over it, then type.
    for _ in 0..30 {
        press(&mut f.app, KeyCode::Backspace);
    }
    for c in "example.test/cart".chars() {
        press(&mut f.app, KeyCode::Char(c));
    }
    press(&mut f.app, KeyCode::Enter);
    assert_eq!(
        sent(&mut f),
        vec![FeedCommand::Input {
            id: 1,
            input: ViewInput::Navigate("https://example.test/cart".to_owned()),
        }]
    );
    assert_eq!(f.app.editor_mut().text(), "", "the URL line took the typing");
    assert!(
        header_has(&mut f.app, "Browser"),
        "the Browser tab's title in the header after the nav"
    );
}

#[test]
fn ctrl_l_is_the_model_selector_while_the_column_shows_and_never_the_url_line() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    press_ctrl(&mut f.app, 'l');
    assert!(
        !f.app.browser().expect("browser view").has_focus(),
        "the URL line is F6's"
    );
    assert!(sent(&mut f).is_empty(), "nothing goes to the page");
    assert!(f.app.browser().expect("browser view").shown(), "the column stays");
}

#[test]
fn ctrl_l_with_the_view_focused_focuses_the_url_line_and_is_not_a_page_key() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    let picture_top = header_row(&mut f.app) + 1;
    f.app.handle_terminal(
        mouse_event(MouseEventKind::Down(MouseButton::Left), COLUMN_X, picture_top),
        Instant::now(),
    );
    sent(&mut f);
    press_ctrl(&mut f.app, 'l');
    assert!(sent(&mut f).is_empty(), "Ctrl+L is not sent to the page");
    assert!(
        matches!(f.app.browser().expect("browser view").focus(), Focus::Url(_)),
        "the URL line has the focus"
    );
    // In the URL line Ctrl+L does nothing (it is not /model either).
    press_ctrl(&mut f.app, 'l');
    assert!(matches!(f.app.browser().expect("browser view").focus(), Focus::Url(_)));
    assert!(sent(&mut f).is_empty(), "still nothing for the page");
}

#[test]
fn f6_on_the_focused_view_opens_the_url_line_and_is_not_sent_to_the_page() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    let picture_top = header_row(&mut f.app) + 1;
    f.app.handle_terminal(
        mouse_event(MouseEventKind::Down(MouseButton::Left), COLUMN_X, picture_top),
        Instant::now(),
    );
    sent(&mut f);
    press(&mut f.app, KeyCode::F(6));
    assert!(
        matches!(f.app.browser().expect("browser view").focus(), Focus::Url(_)),
        "the URL line has the focus"
    );
    assert!(sent(&mut f).is_empty(), "F6 is the app's, not the page's");
}

/// The viewport the column wants on the app's cell size (the app reads the real cell size only at start and on resize,
/// so a test sees the fallback cell).
fn wanted(app: &App) -> (u32, u32, u32) {
    let area = app
        .browser()
        .expect("browser view")
        .image_area()
        .expect("the column is drawn");
    let size = viewport_for(area, FALLBACK, None).expect("a size the daemon takes");
    (size.width, size.height, size.scale)
}

/// A driven stream on screen, with the column drawn and its size sent once it settled.
fn settled_column(f: &mut Fixture) -> Instant {
    deliver(f, vec![hello(true), frame(1, colour(1))]);
    buffer(&mut f.app, WIDTH, HEIGHT);
    let t0 = Instant::now();
    f.app.tick(t0);
    f.app.tick(t0 + Duration::from_millis(160));
    assert_eq!(sizes(f), vec![wanted(&f.app)], "the first size is sent once it settles");
    t0 + Duration::from_millis(160)
}

#[test]
fn the_column_sends_its_size_once_it_has_settled_and_not_a_repeat() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    buffer(&mut f.app, WIDTH, HEIGHT);
    let t0 = Instant::now();
    f.app.tick(t0);
    assert!(sizes(&mut f).is_empty(), "a new size waits");
    f.app.tick(t0 + Duration::from_millis(100));
    assert!(sizes(&mut f).is_empty(), "not yet settled at 100 ms");
    f.app.tick(t0 + Duration::from_millis(160));
    assert_eq!(sizes(&mut f), vec![wanted(&f.app)]);
    f.app.tick(t0 + Duration::from_millis(1000));
    assert!(sizes(&mut f).is_empty(), "the same size again sends nothing");
}

#[test]
fn a_resized_column_sends_its_new_size_once_it_settles() {
    let mut f = fixture(true);
    let t0 = settled_column(&mut f);
    let before = wanted(&f.app);
    // A narrower terminal: the column is narrower in cells.
    buffer(&mut f.app, 100, HEIGHT);
    let t1 = t0 + Duration::from_secs(2);
    f.app.tick(t1);
    assert!(sizes(&mut f).is_empty(), "the new size waits");
    f.app.tick(t1 + Duration::from_millis(160));
    let got = sizes(&mut f);
    assert_eq!(got, vec![wanted(&f.app)]);
    assert!(got[0].0 < before.0, "{got:?} is narrower than {before:?}");
}

#[test]
fn a_new_stream_sends_the_size_again() {
    let mut f = fixture(true);
    settled_column(&mut f);
    deliver(&mut f, vec![hello(true)]);
    f.app.tick(Instant::now() + Duration::from_millis(200));
    assert_eq!(
        sizes(&mut f),
        vec![wanted(&f.app)],
        "the daemon has not got the size for the new stream"
    );
}

#[test]
fn a_column_that_closes_sends_no_size() {
    let mut f = fixture(true);
    let t0 = settled_column(&mut f);
    deliver(&mut f, vec![status(false)]);
    buffer(&mut f.app, WIDTH, HEIGHT);
    f.app.tick(t0 + Duration::from_secs(2));
    assert!(sizes(&mut f).is_empty(), "no column, no size");
}

#[test]
fn alt_arrows_and_ctrl_r_on_the_focused_view_send_history_and_reload() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    let picture_top = header_row(&mut f.app) + 1;
    f.app.handle_terminal(
        mouse_event(MouseEventKind::Down(MouseButton::Left), COLUMN_X, picture_top),
        Instant::now(),
    );
    sent(&mut f);
    let alt_left = Event::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT));
    f.app.handle_terminal(alt_left, Instant::now());
    press_ctrl(&mut f.app, 'r');
    assert_eq!(
        sent(&mut f),
        vec![
            FeedCommand::Input {
                id: 2,
                input: ViewInput::History(Direction::Back),
            },
            FeedCommand::Input {
                id: 3,
                input: ViewInput::Reload,
            },
        ]
    );
}

#[test]
fn a_click_on_the_header_buttons_sends_reload() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    let row = header_row(&mut f.app);
    f.app.handle_terminal(
        mouse_event(MouseEventKind::Down(MouseButton::Left), COLUMN_X + 7, row),
        Instant::now(),
    );
    assert_eq!(
        sent(&mut f),
        vec![FeedCommand::Input {
            id: 1,
            input: ViewInput::Reload,
        }]
    );
}

#[test]
fn a_paste_into_the_focused_view_is_text_for_the_page() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    let picture_top = header_row(&mut f.app) + 1;
    f.app.handle_terminal(
        mouse_event(MouseEventKind::Down(MouseButton::Left), COLUMN_X, picture_top),
        Instant::now(),
    );
    sent(&mut f);
    f.app.handle_terminal(Event::Paste("hello".to_owned()), Instant::now());
    assert_eq!(
        sent(&mut f),
        vec![FeedCommand::Input {
            id: 2,
            input: ViewInput::Text("hello".to_owned()),
        }]
    );
    assert_eq!(f.app.editor_mut().text(), "");
}

#[test]
fn ctrl_c_keeps_its_meaning_while_the_view_has_the_focus() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    let picture_top = header_row(&mut f.app) + 1;
    f.app.handle_terminal(
        mouse_event(MouseEventKind::Down(MouseButton::Left), COLUMN_X, picture_top),
        Instant::now(),
    );
    sent(&mut f);
    assert_eq!(press_ctrl(&mut f.app, 'c'), None, "the first press asks for a second");
    assert_eq!(
        press_ctrl(&mut f.app, 'c'),
        Some(AppCommand::Quit),
        "the second quits, as without the view"
    );
    assert!(sent(&mut f).is_empty(), "Ctrl+C is not sent to the page");
}

#[test]
fn ctrl_x_stops_while_driving_and_resumes_through_the_feed_when_paused() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    press_ctrl(&mut f.app, 'x');
    assert_eq!(sent(&mut f), vec![FeedCommand::Stop]);
    deliver(&mut f, vec![paused(PauseReason::Stop)]);
    assert!(
        !f.app.browser().expect("browser view").shown(),
        "an auto-opened column closes on the stop"
    );
    press_ctrl(&mut f.app, 'x');
    assert_eq!(sent(&mut f), vec![FeedCommand::Resume], "resume with the column closed");
    assert!(
        !f.app.browser().expect("browser view").shown(),
        "the column stays closed until the agent drives again"
    );
    deliver(&mut f, vec![status(true)]);
    assert!(f.app.browser().expect("browser view").shown(), "driving again opens it");
    press_ctrl(&mut f.app, 'x');
    assert_eq!(sent(&mut f), vec![FeedCommand::Stop], "and the next Ctrl+X stops again");
}

#[test]
fn the_takeover_opens_the_column_and_is_the_badge_and_ctrl_x_resumes() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    deliver(
        &mut f,
        vec![ViewEvent::Status {
            driving: false,
            tab_id: Some(7),
            reason: Some(PauseReason::User),
        }],
    );
    assert!(
        f.app.browser().expect("browser view").shown(),
        "the operator has the browser: the column stays"
    );
    assert_eq!(f.app.browser().expect("browser view").badge(), BrowserBadge::Takeover);
    assert!(
        !on_screen(&mut f.app, "you have control"),
        "the header carries no takeover text"
    );
    press_ctrl(&mut f.app, 'x');
    assert_eq!(sent(&mut f), vec![FeedCommand::Resume]);
}

#[test]
fn a_hello_with_user_control_opens_the_column_without_auto_open() {
    let mut f = fixture(false);
    deliver(&mut f, vec![hello_with(false, Some(PauseReason::User))]);
    assert!(f.app.browser().expect("browser view").shown());
    assert_eq!(f.app.browser().expect("browser view").badge(), BrowserBadge::Takeover);
}

#[test]
fn a_stop_closes_an_auto_opened_column_but_not_a_pinned_one() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    deliver(&mut f, vec![paused(PauseReason::Stop)]);
    assert!(
        !f.app.browser().expect("browser view").shown(),
        "auto-opened: closed by the stop"
    );
    assert_eq!(
        f.app.browser().expect("browser view").badge(),
        BrowserBadge::Stopped,
        "the badge is the stop, closed column or not"
    );

    let mut pinned = unmounted_app();
    let (events, feed, mut commands) = tool_feed();
    pinned.browser_request(BrowserRequest::Open(feed));
    events.send(hello(true)).expect("feed open");
    events.send(frame(1, colour(1))).expect("feed open");
    events.send(paused(PauseReason::Stop)).expect("feed open");
    pinned.tick(Instant::now());
    assert!(
        pinned.browser().expect("browser view").shown(),
        "pinned by the tool: the stop keeps the column"
    );
    assert_eq!(pinned.browser().expect("browser view").badge(), BrowserBadge::Stopped);
    pinned.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
        Instant::now(),
    );
    assert!(matches!(commands.try_recv(), Ok(FeedCommand::Resume)));
}

#[test]
fn the_keys_of_the_closed_column_are_not_the_prompts_while_driven_without_it() {
    // Auto-open off and the agent drives: no column, no focus, and the prompt keeps every key.
    let mut f = fixture(false);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    press_ctrl(&mut f.app, 'l');
    assert!(!on_screen(&mut f.app, "waiting for the browser"));
    assert!(sent(&mut f).is_empty(), "no column, no stop, no URL line");
}

// The element picker in the app: the header button and Ctrl+E send `pick` on the feed (Ctrl+E only with the view
// focused), Esc cancels, a picked element goes into the prompt at its cursor and ends pick mode, and no click reaches
// the page while picking.

/// The picker's header button: the glyph's cell of the header row (the buttons are three cells wide).
const PICK_COLUMN: u16 = COLUMN_X + 10;

/// The app with the column shown (driving), its first frame, and the picker's header button clicked: pick mode is on.
fn picking_app() -> Fixture {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    let row = header_row(&mut f.app);
    f.app.handle_terminal(
        mouse_event(MouseEventKind::Down(MouseButton::Left), PICK_COLUMN, row),
        Instant::now(),
    );
    assert!(f.app.browser().expect("browser view").picking());
    f
}

#[test]
fn the_picker_button_sends_pick_on_then_off() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    let row = header_row(&mut f.app);
    f.app.handle_terminal(
        mouse_event(MouseEventKind::Down(MouseButton::Left), PICK_COLUMN, row),
        Instant::now(),
    );
    assert_eq!(sent(&mut f), vec![FeedCommand::Pick { on: true }]);
    f.app.handle_terminal(
        mouse_event(MouseEventKind::Down(MouseButton::Left), PICK_COLUMN, row),
        Instant::now(),
    );
    assert_eq!(sent(&mut f), vec![FeedCommand::Pick { on: false }]);
}

#[test]
fn ctrl_e_toggles_pick_mode_only_with_the_view_focused() {
    let mut f = fixture(true);
    deliver(&mut f, vec![hello(true), frame(1, colour(1))]);
    press_ctrl(&mut f.app, 'e');
    assert!(sent(&mut f).is_empty(), "the prompt has the focus: no pick");
    let picture_top = header_row(&mut f.app) + 1;
    f.app.handle_terminal(
        mouse_event(MouseEventKind::Down(MouseButton::Left), COLUMN_X, picture_top),
        Instant::now(),
    );
    sent(&mut f);
    press_ctrl(&mut f.app, 'e');
    assert_eq!(sent(&mut f), vec![FeedCommand::Pick { on: true }]);
    press_ctrl(&mut f.app, 'e');
    assert_eq!(sent(&mut f), vec![FeedCommand::Pick { on: false }]);
}

#[test]
fn esc_cancels_pick_mode_sends_pick_off_and_inserts_nothing() {
    let mut f = picking_app();
    assert_eq!(sent(&mut f), vec![FeedCommand::Pick { on: true }]);
    press(&mut f.app, KeyCode::Esc);
    assert!(!f.app.browser().expect("browser view").picking());
    assert_eq!(sent(&mut f), vec![FeedCommand::Pick { on: false }]);
    assert_eq!(f.app.editor_mut().text(), "", "nothing was inserted");
}

#[test]
fn a_picked_element_is_inserted_at_the_cursor_and_pick_mode_ends() {
    let mut f = picking_app();
    sent(&mut f);
    press(&mut f.app, KeyCode::Char('x'));
    press(&mut f.app, KeyCode::Char('y'));
    press(&mut f.app, KeyCode::Left);
    deliver(
        &mut f,
        vec![ViewEvent::Picked {
            tab_id: Some(7),
            ref_: "e12".to_owned(),
            css: "main > button.buy".to_owned(),
        }],
    );
    assert_eq!(
        f.app.editor_mut().text(),
        "x[element: e12 · css: main > button.buy]y",
        "the text goes in at the cursor"
    );
    assert!(!f.app.browser().expect("browser view").picking());
    assert_eq!(
        sent(&mut f),
        vec![FeedCommand::Pick { on: false }],
        "and pick off is sent"
    );
}

#[test]
fn a_picked_element_with_an_empty_ref_inserts_the_css_form() {
    let mut f = picking_app();
    sent(&mut f);
    deliver(
        &mut f,
        vec![ViewEvent::Picked {
            tab_id: Some(7),
            ref_: String::new(),
            css: "a.more".to_owned(),
        }],
    );
    assert_eq!(f.app.editor_mut().text(), "[element: css: a.more]");
    assert_eq!(sent(&mut f), vec![FeedCommand::Pick { on: false }]);
}

#[test]
fn no_click_reaches_the_page_while_picking() {
    let mut f = picking_app();
    sent(&mut f);
    let picture_top = header_row(&mut f.app) + 1;
    f.app.handle_terminal(
        mouse_event(MouseEventKind::Down(MouseButton::Left), COLUMN_X, picture_top),
        Instant::now(),
    );
    f.app.handle_terminal(
        mouse_event(MouseEventKind::ScrollDown, COLUMN_X, picture_top),
        Instant::now(),
    );
    assert!(sent(&mut f).is_empty(), "no mouse input while picking");
    assert!(
        f.app.browser().expect("browser view").picking(),
        "the clicks did not end pick mode"
    );
}

#[test]
fn a_side_width_change_sends_the_browsers_new_size_once_it_settles() {
    let mut f = fixture(true);
    let t0 = settled_column(&mut f);
    let before = wanted(&f.app);
    // The operator widens the side column (alt+> twice): the picture is wider in cells, so its size must go out again
    // once it settles — the side width is a layout change like a terminal resize.
    for i in 0..2u32 {
        let now = t0 + Duration::from_secs(2) + Duration::from_millis(u64::from(i) * 10);
        f.app
            .handle_terminal(Event::Key(KeyEvent::new(KeyCode::Char('>'), KeyModifiers::ALT)), now);
        buffer(&mut f.app, WIDTH, HEIGHT);
    }
    let t1 = t0 + Duration::from_secs(2) + Duration::from_millis(100);
    f.app.tick(t1);
    assert!(sizes(&mut f).is_empty(), "the new size waits");
    f.app.tick(t1 + Duration::from_millis(160));
    let got = sizes(&mut f);
    assert_eq!(got, vec![wanted(&f.app)], "the column's own new size is sent");
    assert!(got[0].0 > before.0, "{got:?} is wider than {before:?}");
}
