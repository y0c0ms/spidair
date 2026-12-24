//! The kitty path of the boot animation on a fake terminal: the escapes of each frame (transmit, place, delete, in that
//! order), the last frame being the UI alone, the text path writing no escapes, and the enable decision (the probe is
//! skipped under a kitty hint; `No` and `Unknown` keep the text path).

use std::io;
use std::time::{Duration, Instant};

use crossterm::event::Event;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::widgets::Paragraph;
use ratatui::{Frame, Terminal};
use spidair_boot::kitty::Support;
use spidair_boot::kitty_path::{KittyPath, decide};
use spidair_boot::player::{Boot, Outcome, SPIDAIR, Surface, play};
use spidair_boot::pose;
use spidair_boot::scene;
use spidair_theme::Theme;

const COLS: u16 = 100;
const ROWS: u16 = 30;

/// A fake terminal: a clock that moves only when asked, a test backend, the raw escapes written, and the cell size.
struct Fake {
    origin: Instant,
    now: Duration,
    term: Terminal<TestBackend>,
    /// Each render's buffer and whether the cursor was shown.
    frames: Vec<(Buffer, bool)>,
    /// Each `write_raw`, in order.
    writes: Vec<Vec<u8>>,
    cell: (u16, u16),
}

impl Fake {
    fn new(cell: (u16, u16)) -> Self {
        Self {
            origin: Instant::now(),
            now: Duration::ZERO,
            term: Terminal::new(TestBackend::new(COLS, ROWS)).expect("test backend"),
            frames: Vec::new(),
            writes: Vec::new(),
            cell,
        }
    }
}

impl Surface for Fake {
    fn now(&self) -> Instant {
        self.origin + self.now
    }

    fn size(&self) -> io::Result<(u16, u16)> {
        Ok((COLS, ROWS))
    }

    fn render(&mut self, show_cursor: bool, render: &mut dyn FnMut(&mut Frame<'_>)) -> io::Result<()> {
        let done = self
            .term
            .draw(|frame| render(frame))
            .map_err(|e| -> io::Error { match e {} })?;
        self.frames.push((done.buffer.clone(), show_cursor));
        self.now += Duration::from_millis(16);
        Ok(())
    }

    fn poll(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
        self.now += timeout;
        Ok(None)
    }

    fn write_raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.writes.push(bytes.to_vec());
        Ok(())
    }

    fn cell_px(&self) -> (u16, u16) {
        self.cell
    }
}

fn base(frame: &mut Frame<'_>) {
    let area: Rect = frame.area();
    frame.render_widget(Paragraph::new("UI base"), area);
}

/// The escapes of `bytes` in order as (kind, id): `t` transmit, `p` place, `d` delete (the image id), `C` a cursor move.
fn commands(bytes: &[u8]) -> Vec<(char, u32)> {
    let text = String::from_utf8_lossy(bytes);
    let mut out = Vec::new();
    for esc in text.split('\x1b').skip(1) {
        if let Some(graphics) = esc.strip_prefix("_G") {
            let keys = graphics.split(';').next().unwrap_or("");
            let field = |name: &str| {
                keys.split(',')
                    .find_map(|k| k.strip_prefix(name)?.strip_prefix('='))
                    .and_then(|v| v.parse::<u32>().ok())
                    .unwrap_or(0)
            };
            // Continuation chunks of a transmit carry only `m`: no command.
            if keys.contains("a=t") {
                out.push(('t', field("i")));
            } else if keys.contains("a=p") {
                out.push(('p', field("i")));
            } else if keys.contains("a=d") {
                out.push(('d', field("i")));
            }
        } else if esc.starts_with('[') && esc.ends_with('H') {
            out.push(('C', 0));
        }
    }
    out
}

/// Checks one written frame against the live images, and returns how many it placed.
fn check_frame(write: &[u8], live: &mut Vec<u32>) -> usize {
    let cmds = commands(write);
    let kinds: Vec<char> = cmds.iter().map(|c| c.0).collect();
    // A frame with a spider transmits, places, then deletes the previous image; one without only deletes.
    if kinds.contains(&'t') {
        assert_eq!(kinds.first(), Some(&'t'), "a frame starts with its transmit: {kinds:?}");
    } else {
        assert_eq!(kinds, ['d'], "a frame without a spider only deletes: {kinds:?}");
    }
    for (kind, id) in cmds {
        match kind {
            't' => live.push(id),
            'p' => assert!(live.contains(&id), "place of {id} without a transmit"),
            'd' => {
                assert!(live.contains(&id), "delete of {id}, not on the screen");
                live.retain(|i| *i != id);
            }
            _ => {}
        }
    }
    let Some(p) = kinds.iter().position(|k| *k == 'p') else {
        return 0;
    };
    assert_eq!(kinds[p - 1], 'C', "the cursor moves before the place: {kinds:?}");
    assert_eq!(kinds.iter().filter(|k| **k == 'p').count(), 1, "one place per frame");
    1
}

/// The real animation at its own pace: its ending alone has fewer frames than these tests count.
const WHOLE: Boot = Boot {
    pose_while: |t, _, rows| (t < pose::duration_ms(rows)).then(|| (pose::pose_at(t, rows), t < pose::LAUNCH_MS)),
    ..SPIDAIR
};

#[test]
fn each_frame_transmits_places_then_deletes_the_previous_image() {
    let mut fake = Fake::new((10, 20));
    let mut path = KittyPath::default();
    let outcome = play(&mut fake, &WHOLE, &mut base, &Theme::default(), Some(&mut path)).expect("play");
    assert_eq!(outcome, Outcome::Played);
    assert!(
        fake.writes.len() > 50,
        "the spider is sent frame by frame: {}",
        fake.writes.len()
    );

    // Live images: a transmit makes one, a place needs one, a delete removes one. Nothing is left at the end.
    let mut live: Vec<u32> = Vec::new();
    let places: usize = fake.writes.iter().map(|w| check_frame(w, &mut live)).sum();
    assert!(live.is_empty(), "every image is deleted by the last frame: {live:?}");
    assert!(places > 50, "one place per frame with a spider: {places}");
    assert!(path.stats.len() >= fake.writes.len(), "one stat per boot frame drawn");
}

#[test]
fn the_last_frame_is_the_ui_alone_and_the_image_is_gone() {
    let mut fake = Fake::new((10, 20));
    let mut path = KittyPath::default();
    play(&mut fake, &WHOLE, &mut base, &Theme::default(), Some(&mut path)).expect("play");

    let (last, cursor) = fake.frames.last().expect("frames");
    assert!(*cursor, "the UI frame shows the cursor");
    let mut want = Terminal::new(TestBackend::new(COLS, ROWS)).expect("backend");
    let ui = want.draw(base).expect("draw").buffer.clone();
    assert_eq!(*last, ui, "the last boot frame is the first UI frame, cell by cell");
    let last_write = commands(fake.writes.last().expect("a delete at the end"));
    assert_eq!(
        last_write.iter().map(|c| c.0).collect::<Vec<_>>(),
        ['d'],
        "the final write deletes the image"
    );
}

#[test]
fn the_text_path_writes_no_escapes() {
    let mut fake = Fake::new((10, 20));
    play(&mut fake, &WHOLE, &mut base, &Theme::default(), None).expect("play");
    assert!(fake.writes.is_empty(), "no kitty escapes without the kitty path");
    assert!(fake.frames.len() > 50, "the text frames are drawn");
}

#[test]
fn decide_skips_the_probe_under_a_kitty_hint() {
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |key: &str| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| (*v).to_owned())
    };
    let hint = env(&[("TERM_PROGRAM", "ghostty")]);
    assert!(decide(true, hint, || panic!("the probe runs under a kitty hint")));
    assert!(decide(true, env(&[("TERM", "xterm-kitty")]), || panic!("probe")));
    assert!(!decide(
        true,
        env(&[("TERM_PROGRAM", "ghostty"), ("SPIDAIR_BOOT_KITTY", "off")]),
        || panic!("probe")
    ));
}

#[test]
fn decide_keeps_the_text_path_unless_the_probe_says_yes() {
    let plain = |_: &str| None;
    assert!(!decide(false, plain, || panic!("no probe without a tty")));
    assert!(!decide(true, plain, || Support::No));
    assert!(!decide(true, plain, || Support::Unknown));
    assert!(decide(true, plain, || Support::Yes));
}

#[test]
fn the_label_is_on_row_zero_of_the_kitty_path_launcher_only() {
    // The same label as the text path (boot.ts `loadFrame`): row 0 of the first frame starts with it, and no frame of
    // the climb has it.
    let mut fake = Fake::new((10, 20));
    let mut path = KittyPath::default();
    play(&mut fake, &WHOLE, &mut base, &Theme::default(), Some(&mut path)).expect("play");
    let row0 = |buf: &Buffer| -> String { (0..COLS).map(|x| buf[(x, 0)].symbol()).collect() };
    let first = &fake.frames.first().expect("frames").0;
    assert!(
        row0(first).starts_with(scene::LABEL),
        "first frame row 0: {:?}",
        row0(first)
    );
    let boot: Vec<&Buffer> = fake
        .frames
        .iter()
        .filter(|(_, cursor)| !cursor)
        .map(|(b, _)| b)
        .collect();
    let shown: Vec<bool> = boot.iter().map(|b| row0(b).starts_with(scene::LABEL)).collect();
    let gone = shown.iter().position(|s| !s).unwrap_or(shown.len());
    assert!(
        gone > 0 && gone < shown.len(),
        "the label is shown, then gone: {gone} of {}",
        shown.len()
    );
    assert!(shown[gone..].iter().all(|s| !s), "no label in the climb");
}
