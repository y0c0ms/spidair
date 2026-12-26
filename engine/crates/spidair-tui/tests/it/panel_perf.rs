//! Frame budget of the panel work, measured with the real draw paths: the whole app (transcript with a mermaid
//! placeholder, viewer open) into a `TestBackend`, the image view and the browser view into a `Buffer`, and the JPEG
//! decode of a 1920x1080 frame.
//!
//! Each timing test prints one `PERF |` row; the table is the rows of `--nocapture` output. Steady-state rows (a),
//! (c) and (d) must stay under 16.6 ms at p99 in release; debug builds print them without asserting. Rows (b) and (e)
//! are reported only. Run in release, one test at a time:
//! `eb cargo test --release -p spidair-tui --test it panel_perf:: -- --nocapture --test-threads=1`.

use std::hint::black_box;
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use image::{ImageFormat, Rgb, RgbImage};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_browser_view::{Frame, ViewEvent};
use spidair_tui::Theme;
use spidair_tui::app::App;
use spidair_tui::panel::browser::BrowserView;
use spidair_tui::panel::diagram;
use spidair_tui::panel::image::{Caps, Format, ImageMode, ImageView};
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message};

/// The Diagrams view's viewer of `app`: the diagrams the session opened and the shown one.
#[expect(clippy::expect_used, reason = "test helper: the app always has its Diagrams view")]
fn viewer(app: &App) -> &spidair_tui::panel::viewer::Viewer {
    app.diagrams().expect("diagrams view").viewer()
}

/// One frame at 60 Hz.
const BUDGET: Duration = Duration::from_micros(16_600);
const SCREEN: Rect = Rect::new(0, 0, 120, 40);
const WARM_UP: usize = 30;
const FRAMES: usize = 300;
const FENCES: usize = 20;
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
const TRUECOLOR: Caps = Caps {
    kitty: false,
    sixel: false,
    color: true,
    truecolor: true,
};
const PROSE: &str = "The run plans three steps, then writes the report. The flow is below.\n\n";
const FLOW: &str = "```mermaid\nflowchart TD\n  A[Start run] --> B[Plan]\n  B --> C[Write report]\n```\n";

/// Makes every fresh fence distinct, so the diagram cache renders it again.
static NONCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
struct Stats {
    median: Duration,
    p99: Duration,
    max: Duration,
}

fn stats(mut samples: Vec<Duration>) -> Stats {
    samples.sort_unstable();
    let at = |pct: usize| samples[(samples.len() * pct).div_ceil(100).max(1) - 1];
    Stats {
        median: at(50),
        p99: at(99),
        max: samples.last().copied().unwrap_or_default(),
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

fn report(item: &str, s: Stats, n: usize, budgeted: bool) {
    let rule = if budgeted {
        "budget 16.6 ms p99"
    } else {
        "reported, not asserted"
    };
    println!(
        "PERF | {item} | median {:.3} ms | p99 {:.3} ms | max {:.3} ms | n={n} | {rule}",
        ms(s.median),
        ms(s.p99),
        ms(s.max)
    );
}

/// Asserts the steady-state budget in release; debug builds only print.
fn assert_budget(item: &str, s: Stats) {
    if cfg!(debug_assertions) {
        println!("  (debug build: {item} not asserted against the budget)");
        return;
    }
    assert!(s.p99 < BUDGET, "{item}: p99 {:?} is over the 16.6 ms budget", s.p99);
}

fn time_each(n: usize, mut f: impl FnMut()) -> Vec<Duration> {
    (0..n)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed()
        })
        .collect()
}

/// A 1080p-class test frame: a gradient with a tint that changes with `seed`, so each seed is distinct bytes.
fn jpeg(width: u32, height: u32, seed: u32) -> Vec<u8> {
    let img = RgbImage::from_fn(width, height, |px, py| {
        let r = u8::try_from((px + seed) % 256).unwrap_or(0);
        let g = u8::try_from(py % 256).unwrap_or(0);
        let b = u8::try_from((px / 3 + py / 2 + seed) % 256).unwrap_or(0);
        Rgb([r, g, b])
    });
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, ImageFormat::Jpeg)
        .unwrap_or_else(|e| panic!("encode test frame: {e}"));
    out.into_inner()
}

/// Renders `view` until its top-left cell shows something, or fails after ten seconds.
fn settle_image(view: &mut ImageView, area: Rect) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf);
        // A kitty frame leaves its cells blank and queues the escapes for the terminal instead.
        let queued = view.take_pending_write().is_some();
        if queued || buf[(area.x, area.y)].symbol() != " " {
            return;
        }
        assert!(Instant::now() < deadline, "image never became ready");
        std::thread::yield_now();
    }
}

// ---------------------------------------------------------------------------------------------------------------
// (a) The app: transcript with a mermaid placeholder and the viewer open, drawn through `App::draw`.

fn push_text(app: &mut App, text: String) {
    let message = AssistantMessage {
        content: vec![ContentBlock::text(text)],
        ..AssistantMessage::default()
    };
    app.handle_agent(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(message)),
        },
        Instant::now(),
    );
}

fn draw_app(term: &mut Terminal<TestBackend>, app: &mut App) {
    term.draw(|f| app.draw(f)).expect("draw");
}

/// The screen row of the first diagram placeholder, if the last draw showed one.
fn placeholder_row(term: &Terminal<TestBackend>) -> Option<u16> {
    let buf = term.backend().buffer();
    (0..SCREEN.height).find(|&y| {
        let row: String = (0..SCREEN.width).map(|x| buf[(x, y)].symbol()).collect();
        row.contains("◆ diagram:")
    })
}

fn click(app: &mut App, row: u16) {
    let ev = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 2,
        row,
        modifiers: KeyModifiers::NONE,
    });
    app.handle_terminal(ev, Instant::now());
}

#[test]
fn a_steady_frame_with_mermaid_placeholder_and_viewer_open() {
    let _serial = crate::timing_lock();
    let mut app = App::new(Theme::default());
    push_text(&mut app, format!("{PROSE}{FLOW}"));
    let mut term = Terminal::new(TestBackend::new(SCREEN.width, SCREEN.height)).expect("terminal");
    draw_app(&mut term, &mut app);
    let row = placeholder_row(&term).expect("the fence shows as a placeholder");
    click(&mut app, row);
    assert!(viewer(&app).is_open(), "the click opens the viewer");
    draw_app(&mut term, &mut app);
    assert!(
        placeholder_row(&term).is_some(),
        "the placeholder stays in the transcript"
    );

    for _ in 0..WARM_UP {
        draw_app(&mut term, &mut app);
    }
    let s = stats(time_each(FRAMES, || draw_app(&mut term, &mut app)));
    report(
        "(a) App::draw steady, mermaid placeholder, viewer open, 120x40",
        s,
        FRAMES,
        true,
    );
    assert_budget("(a)", s);
}

// ---------------------------------------------------------------------------------------------------------------
// (b) First layout of a fresh mermaid fence: the frame in which the fence arrives.

/// A fresh flowchart body: `small` is two nodes, else a twelve-node top-down chain (the viewer's tall case).
fn fresh_fence_body(small: bool) -> String {
    let n = NONCE.fetch_add(1, Ordering::Relaxed);
    if small {
        return format!("flowchart TD\n  A[Fresh step {n}] --> B[Done]\n");
    }
    let mut body = format!("flowchart TD\n  A[Fresh step {n}] --> B[Step two]\n");
    for i in 2..12u8 {
        let (from, to) = (char::from(b'A' + i - 1), char::from(b'A' + i));
        let line = format!("  {from} --> {to}[Step {}]\n", i + 1);
        body.push_str(&line);
    }
    body
}

#[test]
fn b_first_layout_of_a_fresh_fence() {
    let _serial = crate::timing_lock();
    for small in [true, false] {
        let mut layout = Vec::with_capacity(FENCES);
        let mut render_only = Vec::with_capacity(FENCES);
        for _ in 0..FENCES {
            let body = fresh_fence_body(small);
            let t = Instant::now();
            black_box(diagram::render(&body));
            render_only.push(t.elapsed());

            let mut app = App::new(Theme::default());
            let mut term = Terminal::new(TestBackend::new(SCREEN.width, SCREEN.height)).expect("terminal");
            let t = Instant::now();
            push_text(&mut app, format!("```mermaid\n{body}```\n"));
            draw_app(&mut term, &mut app);
            layout.push(t.elapsed());
            assert!(
                placeholder_row(&term).is_some(),
                "the fresh fence is laid out as a placeholder"
            );
        }
        let shape = if small { "2 nodes" } else { "12 nodes" };
        report(
            &format!("(b) first layout of a fresh fence ({shape}): push + first App::draw"),
            stats(layout),
            FENCES,
            false,
        );
        report(
            &format!("(b) of which diagram::render alone ({shape})"),
            stats(render_only),
            FENCES,
            false,
        );
    }
}

// ---------------------------------------------------------------------------------------------------------------
// (c) The image view: a ready kitty frame and a ready half-block frame at 120x40, from a 1920x1080 JPEG.

/// Time from `set_source` to the frame's first draw, and that draw alone.
fn first_ready_draw(caps: Caps, bytes: &[u8]) -> (Duration, Duration) {
    let mut view = ImageView::with_caps(ImageMode::On, caps);
    let t = Instant::now();
    view.set_source(bytes.to_vec(), Format::Jpeg);
    let deadline = t + Duration::from_secs(20);
    loop {
        let mut buf = Buffer::empty(SCREEN);
        let draw = Instant::now();
        view.render(SCREEN, &mut buf);
        let took = draw.elapsed();
        let queued = view.take_pending_write().is_some();
        if queued || buf[(0, 0)].symbol() != " " {
            return (t.elapsed(), took);
        }
        assert!(Instant::now() < deadline, "frame never became ready");
        std::thread::yield_now();
    }
}

fn steady_image(caps: Caps, bytes: &[u8]) -> Vec<Duration> {
    let mut view = ImageView::with_caps(ImageMode::On, caps);
    view.set_source(bytes.to_vec(), Format::Jpeg);
    settle_image(&mut view, SCREEN);
    for _ in 0..WARM_UP {
        let mut buf = Buffer::empty(SCREEN);
        view.render(SCREEN, &mut buf);
    }
    time_each(FRAMES, || {
        let mut buf = Buffer::empty(SCREEN);
        black_box(view.render(SCREEN, &mut buf));
    })
}

#[test]
fn c_ready_kitty_and_halfblock_frames() {
    let _serial = crate::timing_lock();
    let frame = jpeg(1920, 1080, 0);
    let kitty = stats(steady_image(KITTY, &frame));
    report("(c) ImageView steady, ready kitty frame, 120x40", kitty, FRAMES, true);
    assert_budget("(c) kitty", kitty);

    let sixel = stats(steady_image(SIXEL, &frame));
    report("(c) ImageView steady, ready sixel frame, 120x40", sixel, FRAMES, true);
    assert_budget("(c) sixel", sixel);

    let halfblock = stats(steady_image(TRUECOLOR, &frame));
    report(
        "(c) ImageView steady, ready half-block frame, 120x40",
        halfblock,
        FRAMES,
        true,
    );
    assert_budget("(c) half-block", halfblock);

    let kitty_first: Vec<Duration> = (0..5)
        .map(|i| first_ready_draw(KITTY, &jpeg(1920, 1080, i + 1)).1)
        .collect();
    report(
        "(c) ImageView first draw of a ready kitty frame (transmit), 120x40",
        stats(kitty_first),
        5,
        false,
    );
    let half_first: Vec<Duration> = (0..5)
        .map(|i| first_ready_draw(TRUECOLOR, &jpeg(1920, 1080, i + 10)).1)
        .collect();
    report(
        "(c) ImageView first draw of a ready half-block frame, 120x40",
        stats(half_first),
        5,
        false,
    );
}

// ---------------------------------------------------------------------------------------------------------------
// (d) The browser view: a still frame, and a fresh frame (parse + render in the frame it arrives).

/// Frame events of the view stream, prebuilt so that the timed part is the view's own work.
fn browser_frames(count: u64) -> Vec<ViewEvent> {
    (0..count)
        .map(|i| {
            ViewEvent::Frame(Frame {
                seq: i + 1,
                tab_id: 7,
                url: "https://example.test/shop".to_owned(),
                title: "Shop".to_owned(),
                ts: 1_000 + i,
                width: 1280,
                height: 720,
                css_width: None,
                css_height: None,
                jpeg: jpeg(1280, 720, u32::try_from(i).unwrap_or(0)),
            })
        })
        .collect()
}

#[test]
fn d_browser_still_and_fresh_frames() {
    let _serial = crate::timing_lock();
    let hello = ViewEvent::Hello {
        protocol: 2,
        driving: false,
        tab_id: Some(7),
        reason: None,
    };
    let frames = browser_frames(30);
    let mut view = BrowserView::with_caps(ImageMode::On, TRUECOLOR);
    view.apply(hello);
    view.apply(frames[0].clone());
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let mut buf = Buffer::empty(SCREEN);
        view.render(SCREEN, &mut buf);
        if buf[(0, 1)].symbol() != " " {
            break;
        }
        assert!(Instant::now() < deadline, "browser frame never became ready");
        std::thread::yield_now();
    }

    for _ in 0..WARM_UP {
        let mut buf = Buffer::empty(SCREEN);
        view.render(SCREEN, &mut buf);
    }
    let still = stats(time_each(FRAMES, || {
        let mut buf = Buffer::empty(SCREEN);
        view.render(SCREEN, &mut buf);
    }));
    report("(d) BrowserView render, still frame, 120x40", still, FRAMES, true);
    assert_budget("(d) still", still);

    let mut feed = Vec::with_capacity(FRAMES);
    let mut fresh = Vec::with_capacity(FRAMES);
    for i in 0..FRAMES {
        let msg = frames[i % frames.len()].clone();
        let t = Instant::now();
        view.apply(msg);
        feed.push(t.elapsed());
        let mut buf = Buffer::empty(SCREEN);
        view.render(SCREEN, &mut buf);
        fresh.push(t.elapsed());
    }
    let fresh = stats(fresh);
    report(
        "(d) BrowserView fresh frame: apply + render, 120x40",
        fresh,
        FRAMES,
        true,
    );
    report(
        "(d) of which BrowserView::apply alone (UI thread)",
        stats(feed),
        FRAMES,
        false,
    );
    assert_budget("(d) fresh", fresh);
}

// ---------------------------------------------------------------------------------------------------------------
// (e) The 1920x1080 JPEG decode (worker side) and the UI-thread cost of `set_source`.

#[test]
fn e_decode_1080p_off_the_ui_thread_and_set_source_returns_at_once() {
    let _serial = crate::timing_lock();
    let bytes = jpeg(1920, 1080, 0);

    let decode = time_each(20, || {
        black_box(image::load_from_memory_with_format(&bytes, ImageFormat::Jpeg).expect("decode"));
    });
    report(
        "(e) JPEG 1920x1080 decode, image crate (the worker's first step)",
        stats(decode),
        20,
        false,
    );

    // The UI thread only moves the bytes into the view; the decode waits for the worker.
    let mut view = ImageView::with_caps(ImageMode::On, TRUECOLOR);
    let set_source: Vec<Duration> = (0..20)
        .map(|_| bytes.clone())
        .map(|b| {
            let t = Instant::now();
            view.set_source(b, Format::Jpeg);
            t.elapsed()
        })
        .collect();
    let set = stats(set_source);
    report("(e) ImageView::set_source, 1920x1080 JPEG (UI thread)", set, 20, false);
    if cfg!(debug_assertions) {
        println!("  (debug build: set_source not asserted against 0.5 ms)");
    } else {
        assert!(
            set.median < Duration::from_micros(500),
            "set_source median {:?} >= 0.5 ms",
            set.median
        );
    }

    let (to_ready, last_draw) = first_ready_draw(TRUECOLOR, &bytes);
    report(
        "(e) set_source to ready half-block cells (worker decode + scale + cells)",
        Stats {
            median: to_ready,
            p99: to_ready,
            max: to_ready,
        },
        1,
        false,
    );
    println!("PERF | (e) last UI draw of that frame | {:.3} ms", ms(last_draw));
}
