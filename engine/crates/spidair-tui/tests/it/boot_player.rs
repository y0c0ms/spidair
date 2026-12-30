//! The boot player on a fake terminal and a fake clock: enable rules, skip, pacing, overrun, resize, and the frame
//! composition. The timeline is a stub ([`stub`]) so the loop is tested without the real pose or scene.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::io;
use std::time::{Duration, Instant};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::{Frame, Terminal};
use spidair_anim::FRAME_CAP;
use spidair_tui::app::{App, UiRequest};
use spidair_tui::boot::glyph::GlyphTier;
use spidair_tui::boot::player::{Boot, Outcome, SPIDAIR, Show, Surface, enabled, play};
use spidair_tui::boot::pose::{self, Pose};
use spidair_tui::boot::scene;
use spidair_tui::footer::FooterData;
use spidair_tui::theme::{Theme, Token};

const COLS: u16 = 60;
const ROWS: u16 = 24;
/// The model the footer shows (the bench's model).
const MODEL: &str = "claude-haiku-4-5";

/// Stub timeline: 50 ms per row (1200 ms at 24 rows). No sheet before 100 ms; the sheet at its end (`Some(0.0)`)
/// from 200 to 300 ms; the scene paints two rows and returns 2 (the edge is row 1).
fn stub_duration(rows: u16) -> f64 {
    f64::from(rows) * 50.0
}

fn stub_pose(t_ms: f64, _rows: u16) -> Pose {
    let sheet = if t_ms < 100.0 {
        None
    } else if (200.0..300.0).contains(&t_ms) {
        Some(0.0)
    } else {
        Some(10.0)
    };
    Pose {
        sheet,
        ..Pose::default()
    }
}

fn stub_paint(buf: &mut Buffer, pose: &Pose, _theme: &Theme, _art: GlyphTier) -> u16 {
    buf.set_string(0, 0, "*", Style::default());
    buf.set_string(0, 1, "*", Style::default());
    stub_rows(pose.sheet, buf.area.height)
}

/// Two painted rows once the sheet is on screen; the whole screen before it (as [`scene::painted_rows`]).
fn stub_rows(sheet: Option<f64>, height: u16) -> u16 {
    if sheet.is_none() { height } else { 2 }
}

/// The stub's timeline runs at its own pace, whenever the app is ready.
fn stub_while(t_ms: f64, _ready: Option<f64>, rows: u16) -> Option<(Pose, bool)> {
    (t_ms < stub_duration(rows)).then(|| (stub_pose(t_ms, rows), t_ms < pose::LAUNCH_MS))
}

/// The real timeline at its own pace (Node's), so that a test sees each of its parts at the times of [`pose`].
fn whole_timeline(t_ms: f64, _ready: Option<f64>, rows: u16) -> Option<(Pose, bool)> {
    (t_ms < pose::duration_ms(rows)).then(|| (pose::pose_at(t_ms, rows), t_ms < pose::LAUNCH_MS))
}

/// The real animation on [`whole_timeline`].
const WHOLE: Boot = Boot {
    pose_while: whole_timeline,
    ..SPIDAIR
};

const STUB: Boot = Boot {
    pose_while: stub_while,
    paint: stub_paint,
    rows: stub_rows,
    art: GlyphTier::Nerd,
};

/// The app's base screen: "UI" in the top-left cell.
fn base(frame: &mut Frame<'_>) {
    frame.buffer_mut().set_string(0, 0, "UI", Style::default());
}

/// One drawn frame: when, the cursor flag, and the buffer.
struct Drawn {
    at: Duration,
    show_cursor: bool,
    buffer: Buffer,
}

/// A terminal with a fake clock: drawing costs `cost(index)`, and `events` arrive at their times.
struct Fake {
    origin: Instant,
    now: Duration,
    events: VecDeque<(Duration, Event)>,
    size: (u16, u16),
    term: Terminal<TestBackend>,
    cost: fn(usize) -> Duration,
    drawn: Vec<Drawn>,
}

impl Fake {
    fn new(events: Vec<(Duration, Event)>, cost: fn(usize) -> Duration) -> Self {
        Self {
            origin: Instant::now(),
            now: Duration::ZERO,
            events: events.into(),
            size: (COLS, ROWS),
            term: Terminal::new(TestBackend::new(COLS, ROWS)).unwrap(),
            cost,
            drawn: Vec::new(),
        }
    }

    /// The frames drawn with the scene (not the final one).
    fn boot_frames(&self) -> Vec<&Drawn> {
        self.drawn.iter().filter(|d| !d.show_cursor).collect()
    }
}

impl Surface for Fake {
    fn now(&self) -> Instant {
        self.origin + self.now
    }

    fn size(&self) -> io::Result<(u16, u16)> {
        Ok(self.size)
    }

    fn render(&mut self, show_cursor: bool, render: &mut dyn FnMut(&mut Frame<'_>)) -> io::Result<()> {
        let at = self.now;
        // The test backend cannot fail.
        let done = self
            .term
            .draw(|frame| render(frame))
            .map_err(|e| -> io::Error { match e {} })?;
        let buffer = done.buffer.clone();
        self.drawn.push(Drawn {
            at,
            show_cursor,
            buffer,
        });
        self.now += (self.cost)(self.drawn.len() - 1);
        Ok(())
    }

    fn poll(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
        let due = self.events.front().filter(|(at, _)| *at <= self.now + timeout).cloned();
        let Some((at, ev)) = due else {
            self.now += timeout;
            return Ok(None);
        };
        self.events.pop_front();
        self.now = self.now.max(at);
        if let Event::Resize(cols, rows) = ev {
            self.size = (cols, rows);
            self.term.backend_mut().resize(cols, rows);
        }
        Ok(Some(ev))
    }
}

fn no_cost(_: usize) -> Duration {
    Duration::ZERO
}

fn press(c: char) -> Event {
    Event::Key(KeyEvent {
        code: KeyCode::Char(c),
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    })
}

/// Row `y` without its trailing blanks.
fn text(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width)
        .map(|x| buf[(x, y)].symbol())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

#[test]
fn enabled_rules() {
    let env = |vars: &'static [(&'static str, &'static str)]| {
        let map: HashMap<&str, &str> = vars.iter().copied().collect();
        move |k: &str| map.get(k).map(|v| (*v).to_owned())
    };
    let big = (COLS, ROWS);
    assert!(enabled(true, big, env(&[])));
    assert!(!enabled(false, big, env(&[])), "not a terminal");
    assert!(!enabled(true, big, env(&[("SPIDAIR_BOOT", "0")])));
    for off in ["off", "FALSE", " No "] {
        let map: HashMap<&str, &str> = [("SPIDAIR_BOOT", off)].into_iter().collect();
        assert!(
            !enabled(true, big, move |k| map.get(k).map(|v| (*v).to_owned())),
            "{off}"
        );
    }
    assert!(enabled(true, big, env(&[("SPIDAIR_BOOT", "1")])));
    assert!(!enabled(true, big, env(&[("NO_COLOR", "1")])));
    assert!(
        enabled(true, big, env(&[("NO_COLOR", "")])),
        "an empty NO_COLOR is not set"
    );
    assert!(!enabled(true, (49, ROWS), env(&[])), "too narrow");
    assert!(!enabled(true, (COLS, 13), env(&[])), "too short");
    assert!(enabled(true, (50, 14), env(&[])), "the smallest size");
}

#[test]
fn skip_ends_at_the_key_and_returns_it() {
    let mut fake = Fake::new(vec![(Duration::from_millis(300), press('x'))], no_cost);
    let outcome = play(&mut fake, &STUB, &mut base, &Theme::default(), None).unwrap();
    assert_eq!(outcome, Outcome::Skipped(press('x')));
    let last = fake.drawn.last().unwrap();
    assert!(last.show_cursor, "the final frame is the UI");
    assert!(
        ms(last.at) >= 300.0 && ms(last.at) < 317.0,
        "drawn at the key: {:?}",
        last.at
    );
    assert_eq!(text(&last.buffer, 0), "UI");
}

/// Plays a start whose app is ready once `ready` has passed; returns what was typed.
#[expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]
fn start(fake: &mut Fake, ready: Duration) -> Vec<Event> {
    let mut show = Show::new(SPIDAIR, Theme::default(), None, fake.now());
    while fake.now < ready {
        let label = format!("Loading file\u{2026} {:.1} s", fake.now.as_secs_f64());
        show.load_frame(fake, &label).unwrap();
    }
    show.end(fake, &mut base).unwrap()
}

/// The animation covers the loading and adds only its ending, whether the app is ready before the spider is down or long
/// after it holds the sheet; and it moves in every frame of the wait.
#[test]
fn a_start_ends_shortly_after_the_app_is_ready() {
    for ready in [0, 150, 1000, 2500, 12_000] {
        let mut fake = Fake::new(Vec::new(), no_cost);
        assert_eq!(start(&mut fake, Duration::from_millis(ready)), []);
        let last = fake.drawn.last().unwrap();
        assert_eq!(text(&last.buffer, 0), "UI");
        let over = ms(last.at) - f64::from(u32::try_from(ready).unwrap());
        assert!(
            (over - pose::ENDING_MS).abs() < 35.0,
            "ready at {ready} ms: {over} ms more"
        );
        // The label counts tenths: 16 frames without a change would be a still moment of over a quarter of a second.
        let boot = fake.boot_frames();
        let still = boot.windows(16).find(|w| w.iter().all(|d| d.buffer == w[0].buffer));
        assert!(
            still.is_none(),
            "ready at {ready} ms: still from {:?}",
            still.map(|w| w[0].at)
        );
    }
}

#[test]
fn what_is_typed_while_the_app_loads_is_kept_and_skips_the_ending() {
    let paste = Event::Paste("pasted".into());
    let events = vec![
        (Duration::from_millis(100), press('h')),
        (Duration::from_millis(400), press('i')),
        (Duration::from_millis(900), paste.clone()),
    ];
    let mut fake = Fake::new(events, no_cost);
    let typed = start(&mut fake, Duration::from_millis(3000));
    assert_eq!(typed, [press('h'), press('i'), paste]);
    let last = fake.drawn.last().unwrap();
    assert_eq!(text(&last.buffer, 0), "UI");
    assert!(ms(last.at) < 3020.0, "the app shows once it is ready: {:?}", last.at);
    let loading = fake.boot_frames();
    assert!(
        loading.len() > 170,
        "a key does not stop the picture of a start that loads"
    );
    assert!(text(&loading[60].buffer, 0).starts_with("Loading file\u{2026} 1."));
}

#[test]
fn release_and_mouse_do_not_skip() {
    let release = Event::Key(KeyEvent {
        kind: KeyEventKind::Release,
        ..KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)
    });
    let events = vec![
        (Duration::from_millis(100), release),
        (Duration::from_millis(200), Event::FocusGained),
        (
            Duration::from_millis(300),
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 1,
                row: 1,
                modifiers: KeyModifiers::NONE,
            }),
        ),
    ];
    let mut fake = Fake::new(events, no_cost);
    let outcome = play(&mut fake, &STUB, &mut base, &Theme::default(), None).unwrap();
    assert_eq!(outcome, Outcome::Played);
}

#[test]
fn no_key_plays_every_slot_at_60_fps() {
    let mut fake = Fake::new(Vec::new(), no_cost);
    let outcome = play(&mut fake, &STUB, &mut base, &Theme::default(), None).unwrap();
    assert_eq!(outcome, Outcome::Played);
    let total_ns = 1_200_000_000u64;
    let frames = total_ns.div_ceil(u64::try_from(FRAME_CAP.as_nanos()).unwrap_or(u64::MAX));
    let boot = fake.boot_frames();
    assert_eq!(boot.len() as u64, frames);
    for (k, d) in boot.iter().enumerate() {
        assert_eq!(
            d.at,
            FRAME_CAP * u32::try_from(k).unwrap_or(u32::MAX),
            "frame {k} in its slot"
        );
    }
    let last = fake.drawn.last().unwrap();
    assert!(last.show_cursor);
    assert_eq!(text(&last.buffer, 0), "UI");
    assert_eq!(fake.drawn.len() as u64, frames + 1);
}

#[test]
fn overrun_frame_does_not_burst() {
    // The third frame (slot 2, at 33 ms) takes 50 ms: the next draw is the first slot after 83 ms, which is slot 6.
    fn cost(i: usize) -> Duration {
        if i == 2 {
            Duration::from_millis(50)
        } else {
            Duration::ZERO
        }
    }
    let mut fake = Fake::new(Vec::new(), cost);
    play(&mut fake, &STUB, &mut base, &Theme::default(), None).unwrap();
    let times: Vec<Duration> = fake.boot_frames().iter().take(5).map(|d| d.at).collect();
    assert_eq!(times[..3], [Duration::ZERO, FRAME_CAP, FRAME_CAP * 2]);
    assert_eq!(times[3], FRAME_CAP * 6, "no catch-up frames after the overrun");
    assert_eq!(times[4], FRAME_CAP * 7);
}

#[test]
fn resize_uses_the_new_size() {
    // 40 rows make the timeline 2000 ms long instead of 1200 ms.
    let events = vec![(Duration::from_millis(100), Event::Resize(COLS, 40))];
    let mut fake = Fake::new(events, no_cost);
    play(&mut fake, &STUB, &mut base, &Theme::default(), None).unwrap();
    let last = fake.drawn.last().unwrap();
    assert!(ms(last.at) >= 2000.0, "ends after the new length: {:?}", last.at);
    assert_eq!(last.buffer.area.height, 40);
    let after = fake.drawn.iter().find(|d| ms(d.at) >= 100.0).unwrap();
    assert_eq!(
        after.buffer.area.height, 40,
        "the first frame after the resize has the new size"
    );
}

#[test]
fn first_frame_is_not_blank() {
    let mut fake = Fake::new(Vec::new(), no_cost);
    play(&mut fake, &STUB, &mut base, &Theme::default(), None).unwrap();
    let first = &fake.drawn[0];
    assert_eq!(first.at, Duration::ZERO);
    assert!(
        first.buffer.content.iter().any(|c| c.symbol() != " "),
        "the first frame shows the spider"
    );
    // The stub's second cell: the label does not cover it.
    assert_eq!(text(&first.buffer, 1), "*", "the first frame shows the spider");
}

#[test]
fn sheet_hides_the_base_under_the_edge_while_launching() {
    let mut fake = Fake::new(Vec::new(), no_cost);
    play(&mut fake, &STUB, &mut base, &Theme::default(), None).unwrap();
    // At 150 ms the sheet is at the top: the scene is rows 0..2, and the base row 0 would be under the edge at row 2.
    // The launcher shows nothing under the edge, so row 2 is blank (the base shows from the climb on).
    let frame = fake.boot_frames().into_iter().find(|d| ms(d.at) >= 150.0).unwrap();
    assert_eq!(
        text(&frame.buffer, 0),
        scene::LABEL,
        "the label covers the stub's first cell"
    );
    assert_eq!(text(&frame.buffer, 1), "*");
    assert_eq!(text(&frame.buffer, 2), "", "no base under the edge before the climb");
}

#[test]
fn no_sheet_is_the_scene_over_blank() {
    let mut fake = Fake::new(Vec::new(), no_cost);
    play(&mut fake, &STUB, &mut base, &Theme::default(), None).unwrap();
    let frame = &fake.drawn[0];
    // The launcher's label covers the stub's first cell (row 0 of the scene is its "*").
    assert_eq!(text(&frame.buffer, 0), scene::LABEL);
    assert_eq!(text(&frame.buffer, 1), "*", "the scene under the label");
    assert_eq!(text(&frame.buffer, 2), "", "no base before the grab");
}

#[test]
fn sheet_at_its_end_is_the_base_alone() {
    let mut fake = Fake::new(Vec::new(), no_cost);
    play(&mut fake, &STUB, &mut base, &Theme::default(), None).unwrap();
    let frame = fake.boot_frames().into_iter().find(|d| ms(d.at) >= 250.0).unwrap();
    assert_eq!(text(&frame.buffer, 0), "UI");
    assert_eq!(text(&frame.buffer, 1), "", "no scene at the end of the sheet");
}

#[test]
fn last_boot_frame_is_the_first_ui_frame() {
    // The real timeline over the real app at 100x30, with the footer data the host sends before the UI starts.
    const W: u16 = 100;
    const H: u16 = 30;
    let theme = Theme::default();
    let mut app = App::new(theme.clone());
    let data = FooterData {
        model: Some(MODEL.to_owned()),
        ..FooterData::default()
    };
    app.handle_ui(UiRequest::SetFooterData(Box::new(data)), Instant::now());
    let mut fake = Fake::new(Vec::new(), no_cost);
    fake.size = (W, H);
    fake.term = Terminal::new(TestBackend::new(W, H)).unwrap();
    let mut base = |frame: &mut Frame<'_>| app.draw(frame);
    assert_eq!(
        play(&mut fake, &SPIDAIR, &mut base, &theme, None).unwrap(),
        Outcome::Played
    );
    // The first UI frame: the same draw the UI thread makes once the boot has returned.
    let mut ui = Terminal::new(TestBackend::new(W, H)).unwrap();
    ui.draw(|frame| app.draw(frame)).unwrap();
    let last = fake.drawn.last().unwrap();
    assert!(last.show_cursor, "the last frame is the UI");
    assert!(
        (0..H).any(|y| text(&last.buffer, y).contains(MODEL)),
        "the footer shows the model in the boot's last frame"
    );
    assert!(
        (0..H).any(|y| text(&last.buffer, y).contains(concat!("v", env!("CARGO_PKG_VERSION")))),
        "the welcome is the boot's last frame (the empty transcript)"
    );
    for y in 0..H {
        for x in 0..W {
            assert_eq!(last.buffer[(x, y)], ui.backend().buffer()[(x, y)], "cell ({x}, {y})");
        }
    }
    assert!(fake.boot_frames().len() > 30, "the ending played");
}

#[test]
fn base_rows_follow_the_edge_row() {
    // Every boot frame on the real timeline: the base row r is drawn at screen row r + n, where n is the number of rows
    // the scene paints (the edge row is the last of them). Before the grab and after the climb the rule is the frame
    // itself: the scene over blank, and the base alone.
    const W: u16 = 100;
    const H: u16 = 30;
    let theme = Theme::default();
    let mut app = App::new(theme.clone());
    let mut base_term = Terminal::new(TestBackend::new(W, H)).unwrap();
    base_term.draw(|frame| app.draw(frame)).unwrap();
    let base = base_term.backend().buffer().clone();
    let mut fake = Fake::new(Vec::new(), no_cost);
    fake.size = (W, H);
    fake.term = Terminal::new(TestBackend::new(W, H)).unwrap();
    let mut draw = |frame: &mut Frame<'_>| app.draw(frame);
    play(&mut fake, &WHOLE, &mut draw, &theme, None).unwrap();
    let blank = Buffer::empty(Rect::new(0, 0, W, H));
    let mut climbed = 0;
    for d in fake.boot_frames() {
        let pose = pose::pose_at(ms(d.at), H);
        let n = if pose.sheet.is_none() {
            0
        } else {
            let mut scene = Buffer::empty(Rect::new(0, 0, W, H));
            scene::paint(&mut scene, &pose, &theme, GlyphTier::Nerd)
        };
        if n == 0 || n == H {
            continue;
        }
        if ms(d.at) < pose::LAUNCH_MS {
            // The launcher's part: nothing under the sheet edge (boot.ts `loadFrame`), so no base row there.
            assert_eq!(
                rows_of(&d.buffer, n..H),
                rows_of(&blank, n..H),
                "frame at {:?}: under the edge",
                d.at
            );
            continue;
        }
        climbed += 1;
        for y in n..H {
            for x in 0..W {
                assert_eq!(
                    d.buffer[(x, y)],
                    base[(x, y - n)],
                    "frame at {:?}: screen ({x}, {y}) is base ({x}, {})",
                    d.at,
                    y - n
                );
            }
        }
    }
    assert!(climbed > 50, "the frames with the sheet were checked: {climbed}");
}

/// The real timeline and painter with the terminal fixed (truecolour, quadrants), so the snapshot is the same anywhere.
const CLIMB_FIXED_ENV: Boot = Boot {
    paint: fixed_env_paint,
    ..WHOLE
};

fn fixed_env_paint(buf: &mut Buffer, pose: &Pose, theme: &Theme, _art: GlyphTier) -> u16 {
    let env = |key: &str| match key {
        "COLORTERM" => Some("truecolor".to_owned()),
        "SPIDAIR_GLYPHS" => Some("quadrant".to_owned()),
        _ => None,
    };
    scene::paint_with(buf, pose, theme, &env, GlyphTier::Nerd)
}

#[test]
fn climb_frame_100x30() {
    // One climb frame at 100x30 (3000 ms, the climb): the scene above the sheet edge, and the base under it. The base has its row number on
    // each row, so the rule shows by eye: base row r is drawn on screen row r + n, n the rows the scene paints.
    const W: u16 = 100;
    const H: u16 = 30;
    let theme = Theme::default();
    let mut numbered = |frame: &mut Frame<'_>| {
        for y in 0..H {
            frame
                .buffer_mut()
                .set_string(0, y, format!("base {y:02}"), Style::default());
        }
    };
    let mut fake = Fake::new(Vec::new(), no_cost);
    fake.size = (W, H);
    fake.term = Terminal::new(TestBackend::new(W, H)).unwrap();
    play(&mut fake, &CLIMB_FIXED_ENV, &mut numbered, &theme, None).unwrap();
    let frame = fake
        .boot_frames()
        .into_iter()
        .min_by(|a, b| (ms(a.at) - 3000.0).abs().total_cmp(&(ms(b.at) - 3000.0).abs()))
        .unwrap();
    let mut out = format!("at {:.1} ms\n", ms(frame.at));
    for y in 0..H {
        writeln!(out, "{y:2} {}", text(&frame.buffer, y)).unwrap();
    }
    insta::assert_snapshot!("climb_frame_100x30", out);
}

#[test]
fn label_is_dim_on_row_zero_of_the_launcher_and_gone_in_the_climb() {
    // The real timeline at 100x30: the label (boot.ts `loadFrame`) is on row 0 of the first boot frame, dim, and not in
    // the climb (the last boot frame), where the sheet and the UI are on the screen.
    const W: u16 = 100;
    const H: u16 = 30;
    let theme = Theme::default();
    let mut fake = Fake::new(Vec::new(), no_cost);
    fake.size = (W, H);
    fake.term = Terminal::new(TestBackend::new(W, H)).unwrap();
    let mut base = |frame: &mut Frame<'_>| frame.buffer_mut().set_string(W - 2, 0, "UI", Style::default());
    play(&mut fake, &WHOLE, &mut base, &theme, None).unwrap();
    let frames = fake.boot_frames();
    let first = &frames.first().expect("a boot frame").buffer;
    assert!(
        text(first, 0).starts_with(scene::LABEL),
        "row 0 of the first frame: {:?}",
        text(first, 0)
    );
    assert_eq!(
        first[(0, 0)].fg,
        theme.color(Token::Dim),
        "the label is in the theme's dim colour"
    );
    let last = &frames.last().expect("a boot frame").buffer;
    assert!(
        !text(last, 0).contains("Starting"),
        "no label in the climb: {:?}",
        text(last, 0)
    );
    // The label is the launcher's: once a frame has none, no later frame has it (the climb is the rest of the timeline).
    let shown: Vec<bool> = frames
        .iter()
        .map(|f| text(&f.buffer, 0).starts_with(scene::LABEL))
        .collect();
    let gone = shown.iter().position(|s| !s).unwrap_or(shown.len());
    assert!(
        gone > 0 && gone < shown.len(),
        "the label is shown, then gone: {gone} of {}",
        shown.len()
    );
    assert!(shown[gone..].iter().all(|s| !s), "no label after the launcher");
}

/// The base screen filled with `X` on every cell, so any base cell shows.
fn filled(frame: &mut Frame<'_>) {
    let area = frame.area();
    for y in area.y..area.y + area.height {
        frame
            .buffer_mut()
            .set_string(0, y, "X".repeat(usize::from(area.width)), Style::default());
    }
}

#[test]
fn nothing_under_the_sheet_edge_before_the_climb() {
    // The real timeline at 100x30 over a base that fills every cell: from the peek to the grab's end (before the climb,
    // 2600 ms) no base cell is under the sheet edge (Node draws nothing there until the climb).
    const W: u16 = 100;
    const H: u16 = 30;
    let mut fake = Fake::new(Vec::new(), no_cost);
    fake.size = (W, H);
    fake.term = Terminal::new(TestBackend::new(W, H)).unwrap();
    play(&mut fake, &WHOLE, &mut filled, &Theme::default(), None).unwrap();
    let mut checked = 0;
    for d in fake.boot_frames() {
        let t = ms(d.at);
        if t >= pose::LAUNCH_MS {
            continue;
        }
        let edge = scene::painted_rows(pose::pose_at(t, H).sheet, H);
        assert!(
            !rows_of(&d.buffer, edge..H).contains('X'),
            "base under the edge at {t:.0} ms"
        );
        if edge < H {
            checked += 1;
        }
    }
    assert!(
        checked > 50,
        "frames with a sheet before the climb were checked: {checked}"
    );
}

/// The glyphs of the rows `rows` of `buf`, one string.
fn rows_of(buf: &Buffer, rows: std::ops::Range<u16>) -> String {
    rows.map(|y| text(buf, y)).collect::<Vec<_>>().join("\n")
}

/// A cell with a glyph or a background colour.
fn inked(cell: &ratatui::buffer::Cell) -> bool {
    cell.symbol() != " " || cell.bg != Color::Reset
}

#[test]
fn no_cells_outside_the_spider_thread_sheet_and_label_during_the_drop() {
    // The scene alone (blank base) at 100x30 through the launcher: every drawn cell is the spider or its thread, the
    // sheet strip, or the label on row 0. A particle or a base cell anywhere else would show here.
    const W: u16 = 100;
    const H: u16 = 30;
    let theme = Theme::default();
    let mut fake = Fake::new(Vec::new(), no_cost);
    fake.size = (W, H);
    fake.term = Terminal::new(TestBackend::new(W, H)).unwrap();
    let mut blank = |_: &mut Frame<'_>| {};
    play(&mut fake, &CLIMB_FIXED_ENV, &mut blank, &theme, None).unwrap();
    let mut checked = 0;
    for d in fake.boot_frames() {
        let t = ms(d.at);
        if t >= pose::LAUNCH_MS {
            continue;
        }
        let at = pose::pose_at(t, H);
        // The spider and its thread: the scene without the sheet. The sheet strip: the scene with the spider moved
        // off the screen.
        let mut body = Buffer::empty(Rect::new(0, 0, W, H));
        fixed_env_paint(&mut body, &Pose { sheet: None, ..at }, &theme, GlyphTier::Nerd);
        let mut strip = Buffer::empty(Rect::new(0, 0, W, H));
        fixed_env_paint(&mut strip, &Pose { sy: -1000.0, ..at }, &theme, GlyphTier::Nerd);
        for (i, cell) in d.buffer.content.iter().enumerate() {
            if !inked(cell) {
                continue;
            }
            let at = (
                u16::try_from(i % usize::from(W)).unwrap_or(0),
                u16::try_from(i / usize::from(W)).unwrap_or(0),
            );
            let label = at.1 == 0 && usize::from(at.0) < scene::LABEL.chars().count();
            let allowed = label || inked(&body[at]) || inked(&strip[at]);
            assert!(allowed, "extra cell at {t:.0} ms: {at:?} {:?}", cell.symbol());
            // A bound the painter has no part in: off the sheet's rows, only the spider's columns and the label.
            let y0 = f64::from(at.1) * 2.0;
            let sheet_row = pose::pose_at(t, H)
                .sheet
                .is_some_and(|sheet| y0 + 2.0 > sheet && y0 <= sheet + 0.7);
            let middle = (W / 2 - 13..W / 2 + 14).contains(&at.0);
            assert!(
                label || sheet_row || middle,
                "stray cell at {t:.0} ms: {at:?} {:?}",
                cell.symbol()
            );
        }
        checked += 1;
    }
    assert!(checked > 100, "drop and grab frames were checked: {checked}");
}
