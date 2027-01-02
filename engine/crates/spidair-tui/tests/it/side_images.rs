//! Images on the Diagrams tab: the images the transcript shows (a tool result's image block, an assistant message's) are
//! entries of the Diagrams list, next to the diagrams, with the same Left/Right step, the same newest-first `n/m`
//! position and the same auto-open. Driven through the app's agent events on a `TestBackend`.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use std::io::Cursor;
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::event::{MouseEvent, MouseEventKind};
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use spidair_tui::Theme;
use spidair_tui::app::App;
use spidair_tui::panel::cell::cell_px;
use spidair_tui::panel::image::{Caps, ImageMode};
use spidair_tui::panel::settings::PanelSettings;
use spidair_tui::panel::side::diagrams::{DiagramsView, Shown};
use spidair_tui::panel::side::{RenderCtx, SideView};
use spidair_tui::panel::wheel::Wheel;
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, ImageContent, Message, ToolResultMessage};

const WIDTH: u16 = 100;
const HEIGHT: u16 = 30;

/// A colour terminal without kitty graphics: images are half blocks.
const HALF_BLOCKS: Caps = Caps {
    kitty: false,
    sixel: false,
    color: true,
    truecolor: true,
};

/// A PNG of `w` x `h` pixels, base64 as the transcript holds it.
fn png_base64(w: u32, h: u32) -> String {
    let img = RgbImage::from_pixel(w, h, Rgb([200, 40, 40]));
    let mut bytes = Vec::new();
    DynamicImage::ImageRgb8(img)
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .expect("encode");
    STANDARD.encode(bytes)
}

fn png_block(w: u32, h: u32) -> ContentBlock {
    ContentBlock::Image(ImageContent {
        data: png_base64(w, h),
        mime_type: "image/png".into(),
    })
}

/// A `read` tool result carrying `blocks`.
fn read_result(blocks: Vec<ContentBlock>) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(Message::ToolResult(ToolResultMessage {
            tool_call_id: "call-1".into(),
            tool_name: "read".into(),
            content: blocks,
            ..ToolResultMessage::default()
        })),
    }
}

/// An assistant message ending with `text`.
fn assistant(text: &str) -> AgentEvent {
    let msg = AssistantMessage {
        content: vec![ContentBlock::text(text)],
        ..AssistantMessage::default()
    };
    AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(msg)),
    }
}

/// An app with low motion (a view switch is instant) and the given image mode; the terminal has `caps`.
fn app_with(images: ImageMode, caps: Caps) -> App {
    // Most of the terminal for the column: at the default width the header drops the position before the zoom level,
    // so this keeps both the `n/m` position and the zoom level visible, and the foot shows the whole label.
    let settings = PanelSettings {
        images,
        width_pct: 80,
        ..PanelSettings::default()
    }
    .with_low_motion(true);
    App::new(Theme::default())
        .with_panel_settings(settings)
        .with_browser_caps(caps)
}

/// Draws `app` on a `WIDTH` x `HEIGHT` terminal.
fn draw(app: &mut App) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

/// The screen rows, trailing blanks trimmed.
fn rows(buf: &Buffer) -> Vec<String> {
    (0..HEIGHT)
        .map(|y| {
            let row: String = (0..WIDTH).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

/// Alt+`c` picks a side view; the Diagrams view is `2`.
fn alt(app: &mut App, c: char) {
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)),
        Instant::now(),
    );
}

fn key(app: &mut App, code: KeyCode) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), Instant::now());
}

/// The counter of the row over the tab (`item 1 of 2`, one item without the row) with the header's zoom level.
fn meta_of(buf: &Buffer) -> String {
    let screen = rows(buf);
    let zoom = screen[0].split_whitespace().find(|w| w.ends_with('%'));
    let Some(zoom) = zoom else {
        return String::new();
    };
    let counter = screen.iter().find_map(|row| {
        let words: Vec<&str> = row.split_once("item ")?.1.split_whitespace().collect();
        Some(format!("{}/{}", words.first()?, words.get(2)?))
    });
    format!("{} · {zoom}", counter.unwrap_or_else(|| "1/1".to_owned()))
}

const FLOW: &str = "```mermaid\nflowchart TD\n  A[Images tab probe 9d1f] --> B[Done]\n```\n";

#[test]
fn an_image_a_tool_result_shows_is_listed_and_opens_the_tab() {
    let mut app = app_with(ImageMode::Auto, HALF_BLOCKS);
    draw(&mut app);
    app.handle_agent(
        &read_result(vec![ContentBlock::text("logo"), png_block(16, 16)]),
        Instant::now(),
    );
    draw(&mut app);
    assert_eq!(
        app.side().current_id(),
        Some("diagrams"),
        "the newest image opens the tab"
    );
    let view = app.diagrams().expect("diagrams view");
    assert_eq!(view.count(), 1, "the image is an entry of the list");
    assert_eq!(view.current(), None, "an image is not a diagram");
    assert_eq!(meta_of(&draw(&mut app)), "1/1 · 100%");
}

#[test]
fn an_image_block_of_an_assistant_message_is_listed_too() {
    let mut app = app_with(ImageMode::Auto, HALF_BLOCKS);
    draw(&mut app);
    let msg = AssistantMessage {
        content: vec![ContentBlock::text("here"), png_block(8, 8)],
        ..AssistantMessage::default()
    };
    app.handle_agent(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(msg)),
        },
        Instant::now(),
    );
    assert_eq!(app.diagrams().expect("diagrams view").count(), 1);
    assert_eq!(app.side().current_id(), Some("diagrams"));
}

#[test]
fn the_same_image_twice_is_one_entry_and_a_text_result_is_none() {
    let mut app = app_with(ImageMode::Auto, HALF_BLOCKS);
    draw(&mut app);
    let block = png_block(12, 12);
    app.handle_agent(&read_result(vec![block.clone()]), Instant::now());
    app.handle_agent(&read_result(vec![block]), Instant::now());
    app.handle_agent(&read_result(vec![ContentBlock::text("no image")]), Instant::now());
    assert_eq!(app.diagrams().expect("diagrams view").count(), 1);
    assert_eq!(app.side().current_id(), Some("diagrams"));
}

#[test]
fn a_diagram_and_an_image_are_both_listed_with_1_of_2_and_2_of_2() {
    let mut app = app_with(ImageMode::Auto, HALF_BLOCKS);
    draw(&mut app);
    app.handle_agent(&assistant(FLOW), Instant::now());
    app.handle_agent(&read_result(vec![png_block(16, 16)]), Instant::now());
    draw(&mut app);
    let view = app.diagrams().expect("diagrams view");
    assert_eq!(view.count(), 2, "one diagram and one image");
    assert!(
        matches!(view.shown(), Some(Shown::Image(_))),
        "the image is the newest, so it is shown"
    );
    assert_eq!(meta_of(&draw(&mut app)), "1/2 · 100%", "the image is the newest");

    // Alt+2 shows the Diagrams tab with the keys; Right goes to the older entry, the diagram; Left back to the image.
    alt(&mut app, '2');
    key(&mut app, KeyCode::Right);
    let view = app.diagrams().expect("diagrams view");
    assert!(view.current().is_some(), "Right reaches the diagram");
    assert_eq!(meta_of(&draw(&mut app)), "2/2 · 100%");
    key(&mut app, KeyCode::Left);
    assert_eq!(meta_of(&draw(&mut app)), "1/2 · 100%");
    assert_eq!(app.diagrams().expect("diagrams view").current(), None);
}

#[test]
fn with_the_mode_off_the_image_shows_its_label_and_is_still_listed() {
    let mut app = app_with(ImageMode::Off, HALF_BLOCKS);
    draw(&mut app);
    app.handle_agent(&read_result(vec![png_block(16, 16)]), Instant::now());
    let body = rows(&draw(&mut app));
    assert_eq!(app.diagrams().expect("diagrams view").count(), 1);
    assert!(
        body.iter().any(|r| r.contains("[image: image/png,")),
        "the label is the body: {body:#?}"
    );
    assert!(!body.iter().any(|r| r.contains("[image]")), "no placeholder: {body:#?}");
}

#[test]
fn a_type_the_decoder_does_not_take_is_listed_with_its_label() {
    let mut app = app_with(ImageMode::Auto, HALF_BLOCKS);
    draw(&mut app);
    let gif = ContentBlock::Image(ImageContent {
        data: STANDARD.encode(b"GIF89a"),
        mime_type: "image/gif".into(),
    });
    app.handle_agent(&read_result(vec![gif]), Instant::now());
    let body = rows(&draw(&mut app));
    assert_eq!(app.diagrams().expect("diagrams view").count(), 1);
    assert!(body.iter().any(|r| r.contains("[image: image/gif,")), "{body:#?}");
    let all: String = body.iter().map(|r| r.trim()).collect::<Vec<_>>().join(" ");
    assert!(all.contains("not drawn here"), "the type is the reason: {body:#?}");
    assert!(!all.contains("this terminal"), "{body:#?}");
}

#[test]
fn a_drawn_image_has_its_body_cells_filled_in_half_blocks() {
    let mut app = app_with(ImageMode::On, HALF_BLOCKS);
    draw(&mut app);
    app.handle_agent(&read_result(vec![png_block(16, 16)]), Instant::now());
    // The worker decodes off the UI thread: draw until the frame is ready.
    let mut body = Vec::new();
    for _ in 0..200 {
        body = rows(&draw(&mut app));
        if body.iter().any(|r| r.contains('▀') || r.contains('▄')) {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        body.iter().any(|r| r.contains('▀') || r.contains('▄')),
        "the image is drawn in the body: {body:#?}"
    );
    let footer = body
        .iter()
        .find(|r| r.contains("[image: image/png,"))
        .expect("the label on the foot");
    assert!(
        footer.contains("[-] [+] [fit ^0]"),
        "the label is beside the buttons: {footer:?}"
    );
}

#[test]
fn a_kitty_image_is_queued_when_drawn_and_deleted_when_the_tab_is_left() {
    let kitty = Caps {
        kitty: true,
        sixel: false,
        color: true,
        truecolor: true,
    };
    let mut app = app_with(ImageMode::Auto, kitty);
    draw(&mut app);
    app.handle_agent(&read_result(vec![png_block(16, 16)]), Instant::now());
    let mut placed = None;
    for _ in 0..200 {
        draw(&mut app);
        if let Some(bytes) = app.take_kitty_write() {
            placed = Some(String::from_utf8_lossy(&bytes).into_owned());
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let placed = placed.expect("a kitty placement is queued");
    assert!(placed.contains("\x1b_G"), "kitty escapes: {placed:?}");

    // Leaving the Diagrams tab removes the image from the terminal, after that frame.
    alt(&mut app, '1');
    draw(&mut app);
    let gone = app.take_kitty_write().map(|b| String::from_utf8_lossy(&b).into_owned());
    assert!(
        gone.is_some_and(|s| s.contains("a=d")),
        "the delete goes out when the tab is not drawn"
    );
}

// Scrolling images on the Diagrams tab: the window of a picture taller than the body moves with the keys, a kitty
// picture scrolled out is deleted, and a sixel picture that moves asks for a full repaint. Driven on the view itself,
// on fixed rects, so the cells and the escapes can be compared exactly.

/// The image's screen rect: a 20-column body of 9 rows and the foot row under it, inside a 24 x 12 screen.
const AREA: Rect = Rect::new(2, 1, 20, 10);
const SCREEN: Rect = Rect::new(0, 0, 24, 12);
/// The rows of the body above the foot.
const BODY_ROWS: u16 = 9;

const KITTY: Caps = Caps {
    kitty: true,
    sixel: false,
    color: true,
    truecolor: true,
};

const SIXEL: Caps = Caps {
    kitty: false,
    sixel: true,
    color: true,
    truecolor: true,
};

/// A PNG of `w` x `h` pixels whose rows differ, so a scrolled window is told apart from the one before it.
fn gradient_base64(w: u32, h: u32) -> String {
    let img = RgbImage::from_fn(w, h, |_, y| {
        let v = u8::try_from(y * 4).unwrap_or(u8::MAX);
        Rgb([v, 255 - v, 90])
    });
    let mut bytes = Vec::new();
    DynamicImage::ImageRgb8(img)
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .expect("encode");
    STANDARD.encode(bytes)
}

/// The Diagrams view listing one 16 x 64 image (four times as tall as it is wide: taller than the body at 20 columns).
fn tall_view(caps: Caps, mode: ImageMode) -> DiagramsView {
    let mut view = DiagramsView::default();
    view.set_images(mode, caps);
    view.show_image(&ImageContent {
        data: gradient_base64(16, 64),
        mime_type: "image/png".into(),
    });
    view
}

/// One frame of the view in `AREA`: the screen (cells outside `AREA` are `X`) and the escapes queued while drawing.
struct Frame {
    buf: Buffer,
    placed: String,
}

fn draw_once(view: &mut DiagramsView) -> Frame {
    let mut buf = Buffer::empty(SCREEN);
    buf.content.iter_mut().for_each(|c| {
        c.set_symbol("X");
    });
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: spidair_tui::prompt_frame::icons::IconMode::Unicode,
    };
    view.render(AREA, &mut buf, &cx);
    let placed = view
        .take_pending_write()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    Frame { buf, placed }
}

/// Draws until the picture is on the screen: half-block cells in the body, or escapes queued.
fn settle(view: &mut DiagramsView) -> Frame {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let frame = draw_once(view);
        let drawn = (AREA.y..AREA.y + BODY_ROWS)
            .any(|y| (AREA.x..AREA.right()).any(|x| matches!(frame.buf[(x, y)].symbol(), "▀" | "▄")));
        if drawn || !frame.placed.is_empty() || Instant::now() > deadline {
            return frame;
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn press(view: &mut DiagramsView, code: KeyCode, times: usize) {
    for _ in 0..times {
        view.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }
}

/// The `key=value` pairs of the placement escape (`a=p`) in `text`.
fn placement(text: &str) -> Vec<(String, String)> {
    let esc = text
        .split("\x1b\\")
        .find(|e| e.contains("a=p,"))
        .expect("a kitty placement");
    let body = &esc[esc.find("a=p,").expect("a=p")..];
    body.split(',')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

fn field(pairs: &[(String, String)], key: &str) -> String {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map_or_else(|| panic!("no {key}= in {pairs:?}"), |(_, v)| v.clone())
}

/// The id of the picture transmitted in `text` (its `a=t` escape).
fn transmitted(text: &str) -> String {
    let at = text.find("a=t,").expect("an a=t escape");
    text[at..]
        .split(',')
        .find_map(|kv| kv.strip_prefix("i="))
        .expect("an i= key")
        .chars()
        .take_while(char::is_ascii_digit)
        .collect()
}

/// The cell of `buf` at `(x, y)` as a comparable tuple: symbol and both colours.
fn cell(buf: &Buffer, x: u16, y: u16) -> (String, Color, Color) {
    let c = &buf[(x, y)];
    (c.symbol().to_owned(), c.fg, c.bg)
}

#[test]
fn an_image_taller_than_the_body_scrolls_by_rows_in_half_blocks() {
    let mut view = tall_view(HALF_BLOCKS, ImageMode::Auto);
    let before = settle(&mut view).buf;
    press(&mut view, KeyCode::Down, 2);
    let after = draw_once(&mut view).buf;

    // Natural row 2 is the body's row 0: the rows shift up by two, cell for cell.
    for y in 0..BODY_ROWS - 2 {
        for x in AREA.x..AREA.right() {
            assert_eq!(
                cell(&after, x, AREA.y + y),
                cell(&before, x, AREA.y + y + 2),
                "cell ({x}, {y}) is natural row {}",
                y + 2
            );
        }
    }
    assert_ne!(
        (AREA.x..AREA.right())
            .map(|x| cell(&after, x, AREA.y))
            .collect::<Vec<_>>(),
        (AREA.x..AREA.right())
            .map(|x| cell(&before, x, AREA.y))
            .collect::<Vec<_>>(),
        "the window moved"
    );
    // The foot row and everything outside the area are untouched.
    for x in AREA.x..AREA.right() {
        assert_eq!(cell(&after, x, AREA.bottom() - 1), cell(&before, x, AREA.bottom() - 1));
    }
    for y in 0..SCREEN.height {
        for x in 0..SCREEN.width {
            if !AREA.contains((x, y).into()) {
                assert_eq!(after[(x, y)].symbol(), "X", "({x}, {y}) is outside the area");
            }
        }
    }
    let foot: String = (AREA.x..AREA.right())
        .map(|x| after[(x, AREA.bottom() - 1)].symbol())
        .collect();
    assert!(
        foot.starts_with("[image: image/png,"),
        "the foot is the label, cut to the width: {foot:?}"
    );
}

#[test]
fn a_kitty_image_scrolls_its_crop_with_matching_rows_and_pixel_offset() {
    let (_, cell_h) = cell_px();
    let mut view = tall_view(KITTY, ImageMode::Auto);
    let first = settle(&mut view).placed;
    let fits = placement(&first);
    assert_eq!(field(&fits, "r"), BODY_ROWS.to_string(), "the body's rows at the top");
    assert_eq!(field(&fits, "y"), "0");

    press(&mut view, KeyCode::Down, 3);
    let moved = draw_once(&mut view).placed;
    let crop = placement(&moved);
    assert_eq!(field(&crop, "r"), BODY_ROWS.to_string(), "still the body's rows");
    assert_eq!(
        field(&crop, "y"),
        (3 * cell_h).to_string(),
        "the crop starts 3 rows down"
    );
    assert_eq!(
        field(&crop, "h"),
        (u32::from(BODY_ROWS) * u32::from(cell_h)).to_string()
    );
    assert_eq!(field(&crop, "c"), AREA.width.to_string());
    assert!(!moved.contains("a=t,"), "scrolling does not transmit again");
}

#[test]
fn scrolling_until_the_window_is_empty_deletes_the_kitty_image_and_draws_nothing() {
    let mut view = tall_view(KITTY, ImageMode::Auto);
    let first = settle(&mut view).placed;
    let id = transmitted(&first);
    let mut all = first;
    // The picture is 40 rows at this width: 60 presses scroll it past its end (the offset stops there).
    for _ in 0..60 {
        view.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        all.push_str(&draw_once(&mut view).placed);
    }
    let delete = format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\");
    assert_eq!(
        all.matches(&delete).count(),
        1,
        "one delete for the scrolled-out picture"
    );

    let empty = draw_once(&mut view);
    assert!(!empty.placed.contains("a=p"), "nothing placed while empty");
    // Nothing is written to the body: its cells keep the sentinel the caller left there.
    for y in AREA.y..AREA.y + BODY_ROWS {
        for x in AREA.x..AREA.right() {
            assert_eq!(empty.buf[(x, y)].symbol(), "X", "body cell ({x}, {y}) is not drawn");
        }
    }

    // Scrolling back up places it again, transmitted again (the terminal dropped it).
    press(&mut view, KeyCode::Up, 1);
    let back = draw_once(&mut view).placed;
    assert!(back.contains("a=t,"), "the picture is transmitted again: {back:.80}");
    assert_eq!(
        field(&placement(&back), "r"),
        "1",
        "one row of the picture is left in the body"
    );
}

#[test]
fn page_down_and_the_wheel_scroll_an_image_too() {
    let (_, cell_h) = cell_px();
    let mut view = tall_view(KITTY, ImageMode::Auto);
    settle(&mut view);
    let y_of = |view: &mut DiagramsView| field(&placement(&draw_once(view).placed), "y");

    view.on_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    assert_eq!(
        y_of(&mut view),
        (u32::from(BODY_ROWS) * u32::from(cell_h)).to_string(),
        "a page is the body rows"
    );

    let wheel = |kind| MouseEvent {
        kind,
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };
    view.on_mouse(wheel(MouseEventKind::ScrollDown), AREA, Wheel::default());
    assert_eq!(
        y_of(&mut view),
        ((u32::from(BODY_ROWS) + 1) * u32::from(cell_h)).to_string(),
        "the wheel is one line"
    );
    view.on_mouse(wheel(MouseEventKind::ScrollUp), AREA, Wheel::default());
    view.on_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
    assert_eq!(y_of(&mut view), "0", "back at the top");
}

#[test]
fn a_sixel_picture_that_moves_or_leaves_asks_for_a_full_repaint() {
    let mut view = tall_view(SIXEL, ImageMode::Auto);
    settle(&mut view);
    assert!(!view.take_full_repaint(), "the first placement moves nothing");

    press(&mut view, KeyCode::Down, 1);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut moved = false;
    while !moved && Instant::now() < deadline {
        draw_once(&mut view);
        moved = view.take_full_repaint();
        thread::sleep(Duration::from_millis(2));
    }
    assert!(moved, "the picture moved: the screen is repainted");
    assert!(!view.take_full_repaint(), "true once per change");

    // Scrolled past its end, the picture leaves: its cells are blank in both frames, so the repaint is asked again.
    press(&mut view, KeyCode::Down, 60);
    draw_once(&mut view);
    assert!(view.take_full_repaint(), "a picture that leaves asks for a repaint too");
}

#[test]
fn with_the_mode_off_a_scrolled_image_still_shows_its_label() {
    let mut view = tall_view(HALF_BLOCKS, ImageMode::Off);
    press(&mut view, KeyCode::Down, 5);
    let frame = draw_once(&mut view);
    let top: String = (AREA.x..AREA.right())
        .map(|x| frame.buf[(x, AREA.y)].symbol())
        .collect();
    assert!(
        top.starts_with("[image: image/png,"),
        "the label is the body's first row: {top:?}"
    );
    assert!(frame.placed.is_empty(), "no picture is drawn");
}
