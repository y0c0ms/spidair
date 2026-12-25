//! The browser live view with a fake stream: a generator produces the crate's view events (hello, frames with generated
//! JPEGs, captions, status) at a given frame rate, the view applies them, and the drawn buffer is checked: the newest
//! frame wins, captions start and end, a still frame persists, a repeated sequence number changes nothing, the stop
//! command is exact, and an undecodable frame keeps the last one on screen. JSON decoding is the crate's job and is
//! tested there.

use std::io::Cursor;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use image::{ImageFormat, Rgb, RgbImage};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use serde_json::{Value, json};
use spidair_browser_view::{Direction, KeyAction, MouseAction, ViewInput};
use spidair_tui::panel::browser::{
    BrowserBadge, BrowserView, CaptionPhase, Control, Focus, Frame, PauseReason, ViewEvent, element_text, panel_width,
    stop_text,
};
use spidair_tui::panel::image::{Caps, ImageMode};
use spidair_tui::panel::wheel::Wheel;

const TRUECOLOR: Caps = Caps {
    kitty: false,
    sixel: false,
    color: true,
    truecolor: true,
};
const AREA: Rect = Rect {
    x: 0,
    y: 0,
    width: 40,
    height: 12,
};
/// The first row of the image: row 0 is the header.
const BODY_TOP: u16 = 1;
/// The caption row: the last row of the area.
const CAPTION_ROW: u16 = 11;

fn view() -> BrowserView {
    BrowserView::with_caps(ImageMode::On, TRUECOLOR)
}

/// A solid JPEG of `colour`, as the crate's frame carries it.
fn jpeg(colour: [u8; 3]) -> Vec<u8> {
    let img = RgbImage::from_pixel(32, 32, Rgb(colour));
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, ImageFormat::Jpeg)
        .unwrap_or_else(|e| panic!("encode test frame: {e}"));
    out.into_inner()
}

fn hello_event() -> ViewEvent {
    ViewEvent::Hello {
        protocol: 2,
        driving: false,
        tab_id: Some(7),
        reason: None,
    }
}

/// A frame of 32 x 32 pixels that stands for a 1280 x 800 CSS page (the server sent the layout size).
fn frame_event(seq: u64, colour: [u8; 3]) -> ViewEvent {
    ViewEvent::Frame(Frame {
        seq,
        tab_id: 7,
        url: "https://example.test/shop".to_owned(),
        title: "Shop".to_owned(),
        ts: 1_000 + seq,
        width: 32,
        height: 32,
        css_width: Some(1280),
        css_height: Some(800),
        jpeg: jpeg(colour),
    })
}

fn caption_event(phase: CaptionPhase, text: &str) -> ViewEvent {
    ViewEvent::Caption {
        tab_id: Some(7),
        phase,
        text: text.to_owned(),
    }
}

fn status_event(driving: bool) -> ViewEvent {
    ViewEvent::Status {
        driving,
        tab_id: Some(7),
        reason: None,
    }
}

fn paused_event(reason: PauseReason) -> ViewEvent {
    ViewEvent::Status {
        driving: false,
        tab_id: Some(7),
        reason: Some(reason),
    }
}

/// The colour of the i-th frame of a stream: distinct for every i, so a test can tell frames apart.
fn colour(i: u64) -> [u8; 3] {
    let step = u8::try_from(i * 9 % 256).unwrap_or(0);
    [step, 255 - step, 120]
}

/// A fake browser stream at `fps`: a hello, then `count` frames with a caption around every fifth frame and a
/// driving toggle every seventh. Frame `i` (1-based) carries seq `i` and [`colour`]`(i)`. Each event carries its
/// send time, so pacing is visible.
fn fake_stream(fps: u64, count: u64) -> Vec<(Duration, ViewEvent)> {
    let gap = Duration::from_millis(1_000 / fps);
    let mut out = vec![(Duration::ZERO, hello_event())];
    for i in 1..=count {
        let at = gap * u32::try_from(i).unwrap_or(u32::MAX);
        out.push((at, frame_event(i, colour(i))));
        if i % 5 == 0 {
            out.push((
                at,
                caption_event(CaptionPhase::Start, &format!("agent is clicking #item-{i}")),
            ));
        }
        if i % 5 == 1 && i > 1 {
            out.push((at, caption_event(CaptionPhase::End, "")));
        }
        if i % 7 == 0 {
            out.push((at, status_event(i % 14 == 0)));
        }
    }
    out
}

/// Renders until the top-left image cell shows `want` (within JPEG error) or fails after five seconds.
fn settle_on(view: &mut BrowserView, want: [u8; 3]) -> Buffer {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut buf = Buffer::empty(AREA);
        view.render(AREA, &mut buf);
        if shows(&buf, want) || Instant::now() > deadline {
            return buf;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Whether the top-left image cell is painted `want` (within JPEG error). Blank or not yet drawn is `false`.
fn shows(buf: &Buffer, want: [u8; 3]) -> bool {
    match buf[(0, BODY_TOP)].fg {
        Color::Rgb(r, g, b) => near((r, g, b), want, 12),
        _ => false,
    }
}

fn near(got: (u8, u8, u8), want: [u8; 3], tol: u8) -> bool {
    let d = |a: u8, b: u8| a.abs_diff(b) <= tol;
    d(got.0, want[0]) && d(got.1, want[1]) && d(got.2, want[2])
}

/// The text of row `y` across the whole buffer.
fn row(buf: &Buffer, y: u16) -> String {
    (buf.area.x..buf.area.right()).map(|x| buf[(x, y)].symbol()).collect()
}

#[test]
fn burst_keeps_only_the_newest_frame() {
    let mut view = view();
    for seq in 1..=30 {
        view.apply(frame_event(seq, colour(seq)));
    }
    // A late, older frame must not replace the newest one.
    view.apply(frame_event(5, colour(5)));
    let buf = settle_on(&mut view, colour(30));
    assert!(
        shows(&buf, colour(30)),
        "newest frame not shown: {:?}",
        buf[(0, BODY_TOP)].fg
    );
    // Frames keep being newest-only: the old colour never comes back.
    for _ in 0..5 {
        let mut again = Buffer::empty(AREA);
        view.render(AREA, &mut again);
        assert!(!shows(&again, colour(5)), "stale frame drawn");
    }
}

#[test]
fn stale_seq_is_dropped_and_resets_on_hello() {
    let mut view = view();
    view.apply(frame_event(10, colour(10)));
    let at = view.last_frame_at().expect("frame time");
    view.apply(frame_event(9, colour(9)));
    assert_eq!(view.last_frame_at(), Some(at), "stale frame must not count as a frame");
    settle_on(&mut view, colour(10));
    // A new session starts its own sequence.
    view.apply(hello_event());
    view.apply(frame_event(1, colour(1)));
    assert!(shows(&settle_on(&mut view, colour(1)), colour(1)));
}

#[test]
fn repeated_seq_changes_nothing() {
    let mut view = view();
    view.apply(frame_event(1, colour(1)));
    settle_on(&mut view, colour(1));
    let at = view.last_frame_at();
    view.apply(frame_event(1, colour(2)));
    assert_eq!(view.last_frame_at(), at, "repeated frame changed the view");
    assert!(
        shows(&settle_on(&mut view, colour(1)), colour(1)),
        "repeated frame replaced the image"
    );
}

#[test]
fn caption_start_shows_and_end_clears() {
    let mut view = view();
    view.apply(frame_event(1, colour(1)));
    view.apply(caption_event(CaptionPhase::Start, "agent is clicking #buy"));
    let buf = settle_on(&mut view, colour(1));
    assert!(
        row(&buf, CAPTION_ROW).contains("agent is clicking #buy"),
        "{:?}",
        row(&buf, CAPTION_ROW)
    );
    view.apply(caption_event(CaptionPhase::End, ""));
    let mut after = Buffer::empty(AREA);
    view.render(AREA, &mut after);
    assert!(
        !row(&after, CAPTION_ROW).contains("clicking"),
        "caption not cleared: {:?}",
        row(&after, CAPTION_ROW)
    );
}

#[test]
fn header_shows_the_url_not_the_title_and_the_driving_state_is_the_badge() {
    let wide = Rect::new(0, 0, 60, 12);
    let mut view = view();
    let mut before = Buffer::empty(wide);
    view.render(wide, &mut before);
    assert_eq!(
        row(&before, 0).trim_end(),
        " ←  →  r  +   Search or type a URL",
        "before a frame the header has its buttons and the placeholder"
    );
    assert!(row(&before, BODY_TOP).contains("Type a URL above (F6)"));

    view.apply(hello_event());
    view.apply(frame_event(1, colour(1)));
    assert_eq!(view.badge(), BrowserBadge::None, "connected, not driving");
    view.apply(status_event(true));
    let mut buf = Buffer::empty(wide);
    view.render(wide, &mut buf);
    let header = row(&buf, 0);
    assert!(header.contains("https://example.test/shop"), "{header:?}");
    assert!(!header.contains("Shop"), "the title is not in the header: {header:?}");
    assert!(
        !header.contains("driving"),
        "the header carries no driving text: {header:?}"
    );
    assert_eq!(view.badge(), BrowserBadge::Driving);

    view.apply(status_event(false));
    let mut idle = Buffer::empty(wide);
    view.render(wide, &mut idle);
    assert!(!row(&idle, 0).contains("driving"), "{:?}", row(&idle, 0));
    assert_eq!(view.badge(), BrowserBadge::None);
}

#[test]
fn element_text_is_the_ref_and_css_form_or_the_css_form_alone() {
    assert_eq!(
        element_text("e12", "main > button.buy"),
        "[element: e12 · css: main > button.buy]"
    );
    assert_eq!(element_text("", "#hero"), "[element: css: #hero]");
}

#[test]
fn still_frame_persists_after_the_stream_idles() {
    let mut view = view();
    view.apply(frame_event(1, colour(1)));
    let buf = settle_on(&mut view, colour(1));
    let first = view.last_frame_at();
    std::thread::sleep(Duration::from_millis(30));
    for _ in 0..3 {
        let mut idle = Buffer::empty(AREA);
        view.render(AREA, &mut idle);
        assert!(shows(&idle, colour(1)), "still frame lost after idle");
        assert_ne!(
            idle[(0, BODY_TOP)].symbol(),
            " ",
            "blank image area after the first frame"
        );
    }
    assert_eq!(view.last_frame_at(), first, "idle render must not move the frame time");
    assert!(shows(&buf, colour(1)));
}

#[test]
fn paced_stream_moves_the_frame_time_forward() {
    let mut view = view();
    let start = Instant::now();
    let mut last = None;
    // Ten frames at 50 fps: the caller sleeps until each is due, then applies it.
    for (at, event) in fake_stream(50, 10) {
        let due = start + at;
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
        let is_frame = matches!(event, ViewEvent::Frame(_));
        view.apply(event);
        let now = view.last_frame_at();
        if is_frame {
            assert!(now >= last, "frame time went backwards");
            last = now;
        }
    }
    assert!(view.last_frame_at().is_some());
    let buf = settle_on(&mut view, colour(10));
    assert!(shows(&buf, colour(10)), "last paced frame not shown");
}

#[test]
fn fake_stream_captions_and_status_apply_in_order() {
    let mut view = view();
    let mut captions = Vec::new();
    for (_, event) in fake_stream(20, 12) {
        if let ViewEvent::Caption { phase, text, .. } = &event {
            captions.push((*phase, text.clone()));
        }
        view.apply(event);
    }
    assert_eq!(
        captions[0],
        (CaptionPhase::Start, "agent is clicking #item-5".to_owned())
    );
    assert_eq!(captions[1], (CaptionPhase::End, String::new()));
    assert_eq!(
        captions[2],
        (CaptionPhase::Start, "agent is clicking #item-10".to_owned())
    );
    let buf = settle_on(&mut view, colour(12));
    assert!(shows(&buf, colour(12)));
    // Frame 12 is after the caption for 10 and its end at 11: the foot shows no caption.
    assert!(
        !row(&buf, CAPTION_ROW).contains("clicking"),
        "{:?}",
        row(&buf, CAPTION_ROW)
    );
}

#[test]
fn stop_message_is_the_exact_v1_command() {
    let text = stop_text();
    assert_eq!(text, r#"{"v":1,"type":"stop"}"#);
    let value: Value = serde_json::from_str(text).expect("json");
    assert_eq!(value, json!({"v": 1, "type": "stop"}));
}

#[test]
fn undecodable_jpeg_keeps_the_last_drawn_frame() {
    let mut view = view();
    view.apply(frame_event(1, colour(1)));
    settle_on(&mut view, colour(1));
    // A newer frame whose bytes are not a JPEG: the worker fails on them, the previous frame stays on screen.
    view.apply(ViewEvent::Frame(Frame {
        seq: 2,
        tab_id: 7,
        url: "u".to_owned(),
        title: "t".to_owned(),
        ts: 2,
        width: 1,
        height: 1,
        css_width: Some(1280),
        css_height: Some(800),
        jpeg: b"definitely not a jpeg".to_vec(),
    }));
    for _ in 0..20 {
        let mut buf = Buffer::empty(AREA);
        view.render(AREA, &mut buf);
        assert_ne!(buf[(0, BODY_TOP)].symbol(), " ", "bad frame blanked the image");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        shows(&settle_on(&mut view, colour(1)), colour(1)),
        "previous frame not kept"
    );
}

// Input: the mapping of cells to page points, the keys, focus, the URL line, the header buttons, latency, the column
// rule and the takeover marker. No socket: the view's inputs are returned, not sent.

/// For a 32 x 32 frame the body of `AREA` (40 x 10 cells at (0, 1)) holds a 20 x 10 picture at its top-left, so the
/// page (1280 x 800 CSS px) maps onto columns 0..20 and rows 1..11.
/// A view with its first frame applied and drawn once (the header and body rectangles are known to the mouse).
fn drawn_view() -> BrowserView {
    let mut view = view();
    view.apply(hello_event());
    view.apply(frame_event(1, colour(1)));
    let mut buf = Buffer::empty(AREA);
    view.render(AREA, &mut buf);
    view
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn press_key(view: &mut BrowserView, code: KeyCode, modifiers: KeyModifiers) -> Option<(u64, ViewInput)> {
    view.key(key(code, modifiers), Instant::now())
}

/// Focuses the view by a left press in the picture's top-left cell; returns the press's input.
fn focus_by_click(view: &mut BrowserView) -> Option<(u64, ViewInput)> {
    view.mouse(
        mouse(MouseEventKind::Down(MouseButton::Left), 0, 1),
        Instant::now(),
        Wheel::default(),
    )
}

fn key_input(name: &str, text: Option<&str>, modifiers: u32) -> ViewInput {
    ViewInput::Key {
        action: KeyAction::Press,
        key: name.to_owned(),
        text: text.map(str::to_owned),
        modifiers,
    }
}

/// The mouse input inside `sent`, with its coordinates; panics on anything else.
fn mouse_of(sent: Option<(u64, ViewInput)>) -> (MouseAction, f64, f64) {
    match sent {
        Some((_, ViewInput::Mouse { action, x, y, .. })) => (action, x, y),
        other => panic!("expected a mouse input, got {other:?}"),
    }
}

fn close(got: f64, want: f64) -> bool {
    (got - want).abs() < 1e-6
}

#[test]
fn left_press_in_the_picture_sends_the_page_point_under_the_cell_centre() {
    let mut view = drawn_view();
    // Cell (0, 1) is the picture's top-left: its centre is 0.5 / 20 across and 0.5 / 10 down the page.
    let sent = focus_by_click(&mut view);
    let (_, id_input) = sent.clone().expect("a press in the picture is sent");
    assert!(matches!(
        id_input,
        ViewInput::Mouse {
            button: spidair_browser_view::MouseButton::Left,
            click_count: 1,
            ..
        }
    ));
    let (action, x, y) = mouse_of(sent);
    assert_eq!(action, MouseAction::Down);
    assert!(
        close(x, 1280.0 * 0.5 / 20.0) && close(y, 800.0 * 0.5 / 10.0),
        "({x}, {y})"
    );
    assert_eq!(view.focus(), &Focus::View, "a press in the picture focuses the view");
}

#[test]
fn a_press_outside_the_picture_is_not_sent() {
    let mut view = drawn_view();
    // Column 25 is past the picture's 20 columns (the letterbox), row 0 is the header.
    assert_eq!(
        view.mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 25, 5),
            Instant::now(),
            Wheel::default()
        ),
        None
    );
    assert_eq!(
        view.mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 3, 11),
            Instant::now(),
            Wheel::default()
        ),
        None
    );
    assert_eq!(
        view.focus(),
        &Focus::Prompt,
        "a press that sends nothing does not focus"
    );
}

#[test]
fn drag_and_release_follow_the_button_and_clamp_to_the_picture() {
    let mut view = drawn_view();
    focus_by_click(&mut view);
    // Dragged past the bottom right corner: the move is clamped to the picture's last cell.
    let far = view.mouse(
        mouse(MouseEventKind::Drag(MouseButton::Left), 60, 30),
        Instant::now(),
        Wheel::default(),
    );
    let (action, x, y) = mouse_of(far);
    assert_eq!(action, MouseAction::Move);
    assert!(
        close(x, 1280.0 * 19.5 / 20.0) && close(y, 800.0 * 9.5 / 10.0),
        "({x}, {y})"
    );
    let release = view.mouse(
        mouse(MouseEventKind::Up(MouseButton::Left), 60, 30),
        Instant::now(),
        Wheel::default(),
    );
    assert_eq!(mouse_of(release).0, MouseAction::Up);
    // The press ended with the release: a later drag sends nothing.
    assert_eq!(
        view.mouse(
            mouse(MouseEventKind::Drag(MouseButton::Left), 2, 2),
            Instant::now(),
            Wheel::default()
        ),
        None
    );
}

#[test]
fn a_drag_with_another_button_than_the_press_sends_nothing() {
    let mut view = drawn_view();
    focus_by_click(&mut view);
    assert_eq!(
        view.mouse(
            mouse(MouseEventKind::Drag(MouseButton::Right), 2, 2),
            Instant::now(),
            Wheel::default()
        ),
        None
    );
}

#[test]
fn right_and_middle_presses_send_their_button() {
    let mut view = drawn_view();
    let right = view.mouse(
        mouse(MouseEventKind::Down(MouseButton::Right), 0, 1),
        Instant::now(),
        Wheel::default(),
    );
    assert!(matches!(
        right,
        Some((
            _,
            ViewInput::Mouse {
                button: spidair_browser_view::MouseButton::Right,
                ..
            }
        ))
    ));
    let up = view.mouse(
        mouse(MouseEventKind::Up(MouseButton::Right), 0, 1),
        Instant::now(),
        Wheel::default(),
    );
    assert!(matches!(
        up,
        Some((
            _,
            ViewInput::Mouse {
                action: MouseAction::Up,
                ..
            }
        ))
    ));
    let middle = view.mouse(
        mouse(MouseEventKind::Down(MouseButton::Middle), 1, 2),
        Instant::now(),
        Wheel::default(),
    );
    assert!(matches!(
        middle,
        Some((
            _,
            ViewInput::Mouse {
                button: spidair_browser_view::MouseButton::Middle,
                ..
            }
        ))
    ));
}

#[test]
fn wheel_over_the_picture_sends_a_hundred_css_pixels_per_notch() {
    let mut view = drawn_view();
    let down = view.mouse(
        mouse(MouseEventKind::ScrollDown, 3, 4),
        Instant::now(),
        Wheel::default(),
    );
    assert!(matches!(
        down,
        Some((_, ViewInput::Wheel { delta_y, delta_x, .. })) if close(delta_y, 40.0) && close(delta_x, 0.0)
    ));
    let up = view.mouse(mouse(MouseEventKind::ScrollUp, 3, 4), Instant::now(), Wheel::default());
    assert!(matches!(up, Some((_, ViewInput::Wheel { delta_y, .. })) if close(delta_y, -40.0)));
    assert_eq!(
        view.mouse(
            mouse(MouseEventKind::ScrollDown, 30, 4),
            Instant::now(),
            Wheel::default()
        ),
        None,
        "outside the picture"
    );
}

#[test]
fn a_letterboxed_frame_maps_onto_its_drawn_cells_only() {
    // A tall 32 x 128 frame in the 40 x 10 body: 5 x 10 cells drawn at the left (kitty and half blocks alike).
    let mut view = view();
    view.apply(hello_event());
    let tall = ViewEvent::Frame(Frame {
        seq: 1,
        tab_id: 7,
        url: "https://example.test/tall".to_owned(),
        title: String::new(),
        ts: 1,
        width: 32,
        height: 128,
        css_width: None,
        css_height: None,
        jpeg: jpeg(colour(1)),
    });
    view.apply(tall);
    let mut buf = Buffer::empty(AREA);
    view.render(AREA, &mut buf);
    // No CSS size: the page is the 32 x 128 pixels, so the cell (1, 1) centre is 1.5 / 5 across.
    let (_, x, y) = mouse_of(view.mouse(
        mouse(MouseEventKind::Down(MouseButton::Left), 1, 1),
        Instant::now(),
        Wheel::default(),
    ));
    assert!(close(x, 32.0 * 1.5 / 5.0) && close(y, 128.0 * 0.5 / 10.0), "({x}, {y})");
    assert_eq!(
        view.mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 6, 5),
            Instant::now(),
            Wheel::default()
        ),
        None,
        "the blank right of the picture"
    );
}

/// The input of a sent pair, without its id.
fn input_of(sent: Option<(u64, ViewInput)>) -> Option<ViewInput> {
    sent.map(|(_, input)| input)
}

#[test]
fn keys_go_to_the_page_only_while_the_view_has_the_focus() {
    let mut view = drawn_view();
    assert_eq!(
        press_key(&mut view, KeyCode::Char('a'), KeyModifiers::NONE),
        None,
        "the prompt has the key"
    );
    focus_by_click(&mut view);
    let typed = press_key(&mut view, KeyCode::Char('a'), KeyModifiers::NONE);
    assert_eq!(input_of(typed), Some(key_input("a", Some("a"), 0)));
    let enter = press_key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(input_of(enter), Some(key_input("Enter", Some("\r"), 0)));
    let f5 = press_key(&mut view, KeyCode::F(5), KeyModifiers::NONE);
    assert_eq!(input_of(f5), Some(key_input("F5", None, 0)));
    let ctrl_k = press_key(&mut view, KeyCode::Char('k'), KeyModifiers::CONTROL);
    assert_eq!(input_of(ctrl_k), Some(key_input("k", None, 2)));
}

#[test]
fn esc_releases_the_view_and_is_not_sent() {
    let mut view = drawn_view();
    focus_by_click(&mut view);
    assert_eq!(press_key(&mut view, KeyCode::Esc, KeyModifiers::NONE), None);
    assert_eq!(view.focus(), &Focus::Prompt);
    assert_eq!(press_key(&mut view, KeyCode::Char('b'), KeyModifiers::NONE), None);
}

#[test]
fn view_keys_for_history_and_reload_are_not_sent_as_keys() {
    let mut view = drawn_view();
    focus_by_click(&mut view);
    let reload = press_key(&mut view, KeyCode::Char('r'), KeyModifiers::CONTROL);
    assert!(matches!(reload, Some((_, ViewInput::Reload))), "{reload:?}");
    let back = press_key(&mut view, KeyCode::Left, KeyModifiers::ALT);
    assert!(
        matches!(back, Some((_, ViewInput::History(Direction::Back)))),
        "{back:?}"
    );
    let forward = press_key(&mut view, KeyCode::Right, KeyModifiers::ALT);
    assert!(
        matches!(forward, Some((_, ViewInput::History(Direction::Forward)))),
        "{forward:?}"
    );
    assert!(view.is_loading(), "a reload is a navigation in flight");
}

#[test]
fn paste_goes_to_the_page_as_text_while_the_view_has_the_focus() {
    let mut view = drawn_view();
    assert_eq!(view.paste("hi", Instant::now()), None, "the prompt takes the paste");
    focus_by_click(&mut view);
    assert!(matches!(
        view.paste("hi there", Instant::now()),
        Some((_, ViewInput::Text(text))) if text == "hi there"
    ));
}

#[test]
fn f6_edits_the_url_and_enter_navigates() {
    // The app maps F6 to `focus_url` (see panel_browser_app.rs); the view takes the focus it is given.
    let mut view = drawn_view();
    view.focus_url();
    let line = view.url_edit().expect("the URL line has the focus");
    assert_eq!(line.text(), "https://example.test/shop");
    assert_eq!(line.cursor(), "https://example.test/shop".len());
    for _ in 0.."https://example.test/shop".len() {
        press_key(&mut view, KeyCode::Backspace, KeyModifiers::NONE);
    }
    for c in "shop.test/a".chars() {
        press_key(&mut view, KeyCode::Char(c), KeyModifiers::NONE);
    }
    let sent = press_key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        matches!(sent, Some((_, ViewInput::Navigate(ref url))) if url == "https://shop.test/a"),
        "{sent:?}"
    );
    assert_eq!(
        view.focus(),
        &Focus::View,
        "a navigation hands the keys back to the view"
    );
    assert!(view.is_loading());
}

#[test]
fn a_refused_url_stays_in_the_line_with_an_error_until_esc() {
    let mut view = drawn_view();
    view.focus_url();
    for _ in 0..40 {
        press_key(&mut view, KeyCode::Backspace, KeyModifiers::NONE);
    }
    view.paste("javascript:alert(1)", Instant::now());
    assert_eq!(
        press_key(&mut view, KeyCode::Enter, KeyModifiers::NONE),
        None,
        "nothing is sent"
    );
    assert_eq!(
        view.url_edit().and_then(|line| line.error()),
        Some("only http, https and about:blank can be opened")
    );
    // The error shows on the caption row until the next edit.
    let mut buf = Buffer::empty(AREA);
    view.render(AREA, &mut buf);
    assert!(
        row(&buf, CAPTION_ROW).contains("only http"),
        "{:?}",
        row(&buf, CAPTION_ROW)
    );
    assert!(matches!(view.focus(), Focus::Url(_)));
    assert_eq!(press_key(&mut view, KeyCode::Esc, KeyModifiers::NONE), None);
    assert_eq!(
        view.focus(),
        &Focus::Prompt,
        "Esc cancels back to where the URL line was opened from (the prompt)"
    );
}

#[test]
fn header_buttons_send_history_and_reload_and_show_the_enabled_state() {
    let mut view = drawn_view();
    // Before any nav, back and forward are disabled: their clicks send nothing. Reload is always enabled.
    assert_eq!(
        view.mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 0, 0),
            Instant::now(),
            Wheel::default()
        ),
        None
    );
    assert_eq!(
        view.mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 4, 0),
            Instant::now(),
            Wheel::default()
        ),
        None
    );
    view.apply(ViewEvent::Nav {
        tab_id: Some(7),
        url: "https://example.test/cart".to_owned(),
        title: Some("Cart".to_owned()),
        can_back: true,
        can_forward: false,
    });
    assert!(view.can_go_back() && !view.can_go_forward());
    let mut buf = Buffer::empty(AREA);
    view.render(AREA, &mut buf);
    assert_eq!(buf[(1, 0)].symbol(), "←");
    assert!(
        !buf[(1, 0)].modifier.contains(ratatui::style::Modifier::DIM),
        "back is enabled"
    );
    assert!(
        buf[(4, 0)].modifier.contains(ratatui::style::Modifier::DIM),
        "forward is disabled"
    );
    let back = view.mouse(
        mouse(MouseEventKind::Down(MouseButton::Left), 1, 0),
        Instant::now(),
        Wheel::default(),
    );
    assert!(
        matches!(back, Some((_, ViewInput::History(Direction::Back)))),
        "{back:?}"
    );
    assert_eq!(
        view.mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 4, 0),
            Instant::now(),
            Wheel::default()
        ),
        None
    );
    let reload = view.mouse(
        mouse(MouseEventKind::Down(MouseButton::Left), 7, 0),
        Instant::now(),
        Wheel::default(),
    );
    assert!(matches!(reload, Some((_, ViewInput::Reload))), "{reload:?}");
    assert!(view.is_loading());
}

#[test]
fn nav_and_frames_drive_the_tab_bar_interface() {
    let mut view = view();
    assert_eq!(view.tab_label(), "browser");
    assert_eq!(view.tab_meta(), "", "no URL before the first frame");
    view.apply(hello_event());
    view.apply(frame_event(1, colour(1)));
    assert_eq!(view.tab_meta(), "example.test");
    view.apply(ViewEvent::Nav {
        tab_id: Some(7),
        url: "https://shop.test:8443/cart?x=1".to_owned(),
        title: None,
        can_back: false,
        can_forward: true,
    });
    assert_eq!(view.url(), "https://shop.test:8443/cart?x=1");
    assert_eq!(view.tab_meta(), "shop.test");
    assert!(!view.is_loading());
    let mut buf = Buffer::empty(AREA);
    view.render(AREA, &mut buf);
    assert_eq!(view.focus(), &Focus::Prompt);
    assert!(!view.can_go_back() && view.can_go_forward());
}

#[test]
fn navigate_sets_loading_until_a_nav_or_a_frame_comes() {
    let mut view = drawn_view();
    focus_by_click(&mut view);
    view.key(key(KeyCode::Char('x'), KeyModifiers::NONE), Instant::now());
    assert!(!view.is_loading(), "typing is not a navigation");
    view.focus_url();
    view.paste("!", Instant::now());
    press_key(&mut view, KeyCode::Enter, KeyModifiers::NONE);
    assert!(view.is_loading());
    view.apply(frame_event(2, colour(2)));
    assert!(!view.is_loading(), "a frame ends the load");
}

#[test]
fn an_ack_closes_the_latency_of_its_input() {
    let mut view = drawn_view();
    let sent_at = Instant::now();
    let (id, _) = view
        .mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 0, 1),
            sent_at,
            Wheel::default(),
        )
        .expect("sent");
    assert_eq!(view.last_input_latency(), None, "no ack yet");
    view.apply_at(
        ViewEvent::Ack {
            id: id + 100,
            ok: true,
            error: None,
        },
        sent_at + Duration::from_millis(9),
    );
    assert_eq!(view.last_input_latency(), None, "an unknown id times nothing");
    view.apply_at(
        ViewEvent::Ack {
            id,
            ok: true,
            error: None,
        },
        sent_at + Duration::from_millis(30),
    );
    assert_eq!(view.last_input_latency(), Some(Duration::from_millis(30)));
}

#[test]
fn inputs_get_increasing_ids_from_one() {
    let mut view = drawn_view();
    let first = focus_by_click(&mut view).map(|(id, _)| id);
    let second = press_key(&mut view, KeyCode::Char('a'), KeyModifiers::NONE).map(|(id, _)| id);
    assert_eq!((first, second), (Some(1), Some(2)));
}

#[test]
fn ctrl_x_stops_while_driving_and_resumes_while_paused() {
    let mut view = view();
    view.apply(hello_event());
    view.apply(status_event(true));
    assert_eq!(view.control(), Some(Control::Stop));
    assert_eq!(view.control(), None, "one stop per stream");
    view.apply(paused_event(PauseReason::Stop));
    assert_eq!(view.control(), Some(Control::Resume), "stopped: Ctrl+X resumes");
    view.apply(status_event(true));
    assert_eq!(
        view.control(),
        Some(Control::Stop),
        "driving again: the next Ctrl+X stops again"
    );
    view.apply(paused_event(PauseReason::User));
    assert_eq!(
        view.control(),
        Some(Control::Resume),
        "taken by the operator: Ctrl+X resumes"
    );
}

#[test]
fn no_control_before_a_stream_or_when_nothing_is_paused_or_driven() {
    let mut view = view();
    assert_eq!(view.control(), None, "no stream");
    view.apply(hello_event());
    assert_eq!(view.control(), None, "connected, not driving, not paused");
}

#[test]
fn takeover_is_the_badge_and_the_column_stays_open_without_auto_open() {
    let mut view = view();
    view.set_auto_open(false);
    view.apply(ViewEvent::Hello {
        protocol: 2,
        driving: false,
        tab_id: Some(7),
        reason: Some(PauseReason::User),
    });
    assert!(view.shown(), "the operator has the browser: the column shows");
    assert_eq!(view.pause_reason(), Some(PauseReason::User));
    assert_eq!(view.badge(), BrowserBadge::Takeover);
    let mut buf = Buffer::empty(AREA);
    view.render(AREA, &mut buf);
    assert!(!row(&buf, 0).contains("you have control"), "{:?}", row(&buf, 0));
    view.apply(paused_event(PauseReason::Stop));
    assert_eq!(view.badge(), BrowserBadge::Stopped);
    let mut stopped = Buffer::empty(AREA);
    view.render(AREA, &mut stopped);
    assert!(!row(&stopped, 0).contains("stopped"), "{:?}", row(&stopped, 0));
    assert!(!view.shown(), "stopped and not pinned: the column closes");
}

#[test]
fn the_column_rule_pinned_auto_user_and_stop() {
    // Auto-open on, a driven stream: shown. Stopped (not pinned): closed. Pinned: shown whatever the agent does.
    let mut view = view();
    view.apply(hello_event());
    assert!(!view.shown(), "quiet hello, not pinned");
    view.apply(status_event(true));
    assert!(view.shown(), "driving with auto-open");
    view.apply(paused_event(PauseReason::Stop));
    assert!(!view.shown(), "a stop closes an auto-opened column");
    view.pin();
    view.apply(status_event(true));
    view.apply(paused_event(PauseReason::Stop));
    assert!(view.shown(), "a pinned column stays open after a stop");
    view.end();
    assert!(!view.shown(), "the stream's end closes it and unpins");
}

#[test]
fn the_column_rule_without_auto_open_needs_a_pin_or_the_user() {
    let mut view = view();
    view.set_auto_open(false);
    view.apply(hello_event());
    view.apply(status_event(true));
    assert!(!view.shown(), "driving without auto-open does not open the column");
    view.pin();
    assert!(view.shown(), "pinned: the column shows");
    view.end();
    view.apply(hello_event());
    view.apply(paused_event(PauseReason::User));
    assert!(
        view.shown(),
        "the user's control shows the column even without auto-open"
    );
}

#[test]
fn a_stop_or_a_hide_releases_the_focus() {
    let mut view = drawn_view();
    focus_by_click(&mut view);
    assert_eq!(view.focus(), &Focus::View);
    view.apply(paused_event(PauseReason::Stop));
    assert!(!view.shown());
    assert_eq!(view.focus(), &Focus::Prompt, "a hidden column keeps no focus");
}

#[test]
fn the_column_width_is_the_cap_share() {
    assert_eq!(panel_width(120, 60), 72);
}

// The element picker: the header button and Ctrl+E toggle pick mode (the change is queued for `pick`), Esc cancels it,
// a `picked` event inserts its text and ends it, and no mouse input reaches the page while it is on.

/// A drawn view on a shown column: the agent drives, so the column is open and pick mode can be used.
fn pick_view() -> BrowserView {
    let mut view = drawn_view();
    view.apply(status_event(true));
    view
}

fn picked(ref_: &str, css: &str) -> ViewEvent {
    ViewEvent::Picked {
        tab_id: Some(7),
        ref_: ref_.to_owned(),
        css: css.to_owned(),
    }
}

/// The header button of the picker: the glyph's cell of the header row (the buttons are three cells wide).
const PICK_COLUMN: u16 = 10;

#[test]
fn the_picker_button_toggles_pick_mode_and_queues_on_then_off() {
    let mut view = pick_view();
    assert_eq!(
        view.mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), PICK_COLUMN, 0),
            Instant::now(),
            Wheel::default()
        ),
        None
    );
    assert!(view.picking());
    assert_eq!(view.take_pick_request(), Some(true), "the first press sends pick on");
    assert_eq!(view.take_pick_request(), None, "a request is taken once");
    view.mouse(
        mouse(MouseEventKind::Down(MouseButton::Left), PICK_COLUMN, 0),
        Instant::now(),
        Wheel::default(),
    );
    assert!(!view.picking());
    assert_eq!(view.take_pick_request(), Some(false), "the second press sends pick off");
}

#[test]
fn the_picker_button_shows_active_while_picking() {
    let mut view = pick_view();
    let mut off = Buffer::empty(AREA);
    view.render(AREA, &mut off);
    assert!(
        !off[(PICK_COLUMN, 0)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED)
    );
    view.toggle_pick();
    let mut on = Buffer::empty(AREA);
    view.render(AREA, &mut on);
    assert_eq!(on[(PICK_COLUMN, 0)].symbol(), "+");
    assert!(
        on[(PICK_COLUMN, 0)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED),
        "active"
    );
    // The URL field starts after the buttons (12 cells and a blank): the picker does not cover it.
    assert!(row(&on, 0).contains("https://example.test/shop"), "{:?}", row(&on, 0));
}

#[test]
fn ctrl_e_toggles_pick_mode_with_the_view_focused_only() {
    let mut view = pick_view();
    let ctrl_e = KeyModifiers::CONTROL;
    assert_eq!(press_key(&mut view, KeyCode::Char('e'), ctrl_e), None);
    assert!(!view.picking(), "the prompt has the focus: Ctrl+E is not the picker's");
    assert_eq!(view.take_pick_request(), None);
    focus_by_click(&mut view);
    assert_eq!(
        press_key(&mut view, KeyCode::Char('e'), ctrl_e),
        None,
        "taken, not sent to the page"
    );
    assert!(view.picking());
    assert_eq!(view.take_pick_request(), Some(true));
    assert_eq!(press_key(&mut view, KeyCode::Char('e'), ctrl_e), None);
    assert_eq!(view.take_pick_request(), Some(false));
}

#[test]
fn esc_cancels_pick_mode_and_keeps_the_view_focused() {
    let mut view = pick_view();
    focus_by_click(&mut view);
    view.toggle_pick();
    view.take_pick_request();
    assert_eq!(press_key(&mut view, KeyCode::Esc, KeyModifiers::NONE), None);
    assert!(!view.picking());
    assert_eq!(view.take_pick_request(), Some(false), "Esc sends pick off");
    assert!(view.take_picked().is_none(), "no element was picked");
    assert_eq!(view.focus(), &Focus::View, "Esc cancelled the pick, not the focus");
}

#[test]
fn picked_takes_the_element_text_and_ends_pick_mode() {
    let mut view = pick_view();
    view.toggle_pick();
    view.take_pick_request();
    view.apply(picked("e12", "main > button.buy"));
    assert_eq!(
        view.take_picked().as_deref(),
        Some("[element: e12 · css: main > button.buy]")
    );
    assert_eq!(view.take_picked(), None, "the text is taken once");
    assert!(!view.picking(), "a pick ends pick mode");
    assert_eq!(view.take_pick_request(), Some(false), "and sends pick off");
}

#[test]
fn picked_with_an_empty_ref_takes_the_css_form() {
    let mut view = pick_view();
    view.toggle_pick();
    view.take_pick_request();
    view.apply(picked("", "a.more"));
    assert_eq!(view.take_picked().as_deref(), Some("[element: css: a.more]"));
}

#[test]
fn a_picked_event_outside_pick_mode_is_ignored() {
    let mut view = pick_view();
    view.apply(picked("e1", "#x"));
    assert_eq!(view.take_picked(), None);
    assert_eq!(view.take_pick_request(), None);
}

#[test]
fn no_mouse_input_reaches_the_page_while_picking_but_the_header_still_works() {
    let mut view = pick_view();
    view.toggle_pick();
    view.take_pick_request();
    let now = Instant::now();
    assert_eq!(
        view.mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 0, 1),
            now,
            Wheel::default()
        ),
        None,
        "a press"
    );
    assert_eq!(
        view.mouse(
            mouse(MouseEventKind::Drag(MouseButton::Left), 3, 4),
            now,
            Wheel::default()
        ),
        None,
        "a drag"
    );
    assert_eq!(
        view.mouse(
            mouse(MouseEventKind::Up(MouseButton::Left), 3, 4),
            now,
            Wheel::default()
        ),
        None,
        "a release"
    );
    assert_eq!(
        view.mouse(mouse(MouseEventKind::ScrollDown, 3, 4), now, Wheel::default()),
        None,
        "a wheel step"
    );
    assert!(view.picking(), "the presses did not end pick mode");
    let reload = view.mouse(
        mouse(MouseEventKind::Down(MouseButton::Left), 7, 0),
        now,
        Wheel::default(),
    );
    assert!(matches!(reload, Some((_, ViewInput::Reload))), "{reload:?}");
}

#[test]
fn ending_the_stream_or_closing_the_column_leaves_pick_mode() {
    let mut view = pick_view();
    view.toggle_pick();
    view.take_pick_request();
    view.end();
    assert!(!view.picking());
    assert_eq!(view.take_pick_request(), None, "the stream is gone: nothing to send");

    let mut view = pick_view();
    view.toggle_pick();
    view.take_pick_request();
    view.apply(ViewEvent::Status {
        driving: false,
        tab_id: Some(7),
        reason: Some(PauseReason::Stop),
    });
    assert!(!view.shown(), "stopped and not pinned: the column closes");
    assert!(!view.picking(), "a closed column is not picking");
    assert_eq!(view.take_pick_request(), Some(false));
}

/// A drag out of the picture released on the header row ends the press: the page gets the release and the app its mouse.
#[test]
fn a_release_on_the_header_ends_a_press_from_the_picture() {
    let mut view = drawn_view();
    focus_by_click(&mut view);
    let up = view.mouse(
        mouse(MouseEventKind::Up(MouseButton::Left), 3, 0),
        Instant::now(),
        Wheel::default(),
    );
    assert_eq!(mouse_of(up).0, MouseAction::Up);
    assert!(!view.takes_mouse(200, 50));
}

/// A press whose release a dialog took is let go once, where it was last.
#[test]
fn a_press_that_lost_its_release_is_released_where_it_was_last() {
    let mut view = drawn_view();
    assert_eq!(view.release_lost_press(Instant::now()), None, "nothing is pressed");
    focus_by_click(&mut view);
    view.mouse(
        mouse(MouseEventKind::Drag(MouseButton::Left), 60, 30),
        Instant::now(),
        Wheel::default(),
    );
    let (action, x, y) = mouse_of(view.release_lost_press(Instant::now()));
    assert_eq!(action, MouseAction::Up);
    assert!(
        close(x, 1280.0 * 19.5 / 20.0) && close(y, 800.0 * 9.5 / 10.0),
        "({x}, {y})"
    );
    assert!(!view.takes_mouse(200, 50));
}
