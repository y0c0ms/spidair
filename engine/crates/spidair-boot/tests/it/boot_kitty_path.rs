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

/// One escape of a kitty-path frame, with the numbers that place the image.
#[derive(Debug, PartialEq)]
enum Cmd {
    /// Store an image, id.
    Transmit { id: u32 },
    /// Move the cursor to a 1-based row and column.
    Cursor { row: u32, col: u32 },
    /// Place image `id` at the cursor, `cols` by `rows` cells, stacking order `z`.
    Place {
        id: u32,
        placement: u32,
        cols: u32,
        rows: u32,
        z: i32,
        at_cursor: u32,
    },
    /// Delete all placements and the data of image `id`.
    Delete { id: u32 },
}

/// Parses the escapes of one frame in order.
fn commands(bytes: &[u8]) -> Vec<Cmd> {
    let text = String::from_utf8_lossy(bytes);
    let mut out = Vec::new();
    for esc in text.split('\x1b').skip(1) {
        if let Some(graphics) = esc.strip_prefix("_G") {
            let keys = graphics.split('\x1b').next().unwrap_or("");
            let keys = keys.split(';').next().unwrap_or("");
            let field = |name: &str| {
                keys.split(',')
                    .find_map(|k| k.strip_prefix(name)?.strip_prefix('='))
                    .map(str::to_owned)
            };
            let number = |name: &str| {
                field(name)
                    .and_then(|v| v.parse::<u32>().ok())
                    .unwrap_or_else(|| panic!("no numeric `{name}` in {keys:?}"))
            };
            // Continuation chunks of a transmit carry only `m`: no command.
            if keys.contains("a=t") {
                out.push(Cmd::Transmit { id: number("i") });
            } else if keys.contains("a=p") {
                out.push(Cmd::Place {
                    id: number("i"),
                    placement: number("p"),
                    cols: number("c"),
                    rows: number("r"),
                    z: field("z")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or_else(|| panic!("no z in {keys:?}")),
                    at_cursor: number("C"),
                });
            } else if keys.contains("a=d") {
                out.push(Cmd::Delete { id: number("i") });
            }
        } else if let Some(csi) = esc.strip_prefix('[') {
            let Some((row, col)) = csi.strip_suffix('H').and_then(|s| s.split_once(';')) else {
                continue;
            };
            out.push(Cmd::Cursor {
                row: row.parse().unwrap_or_else(|_| panic!("cursor row in {csi:?}")),
                col: col.parse().unwrap_or_else(|_| panic!("cursor col in {csi:?}")),
            });
        }
    }
    out
}

/// Checks one written frame against the live images, and returns how many it placed:
/// a frame with a spider transmits, moves the cursor, places over its box, and then deletes the previous image (the
/// first has none); a frame without a spider only deletes. All numbers are checked: the place is at the cursor, the
/// stacking is under the text, and a delete removes the frame before it, never the one just placed.
fn check_frame(write: &[u8], live: &mut Vec<u32>) -> usize {
    let cmds = commands(write);
    let placed = match cmds.as_slice() {
        [Cmd::Transmit { id: t }, Cmd::Cursor { .. }, Cmd::Place { id, .. }] => {
            assert_eq!(id, t, "the placed image is the one transmitted: {cmds:?}");
            live.push(*t);
            1
        }
        [
            Cmd::Transmit { id: t },
            Cmd::Cursor { .. },
            Cmd::Place { id, .. },
            Cmd::Delete { id: d },
        ] => {
            assert_eq!(id, t, "the placed image is the one transmitted: {cmds:?}");
            assert_eq!(live.first(), Some(d), "the previous image is the one deleted: {cmds:?}");
            live.push(*t);
            live.retain(|i| i != d);
            1
        }
        [Cmd::Delete { id: d }] => {
            assert_eq!(live.as_slice(), [*d], "only the shown image is deleted: {cmds:?}");
            live.clear();
            0
        }
        other => panic!("unexpected frame: {other:?}"),
    };
    if let Some(Cmd::Place {
        placement,
        cols,
        rows,
        z,
        at_cursor,
        ..
    }) = cmds.iter().find(|c| matches!(c, Cmd::Place { .. }))
    {
        assert_eq!(*placement, 1, "the frame is its own placement");
        assert!(*cols > 0 && *rows > 0, "a placed image has cells: {cmds:?}");
        assert_eq!(*z, -1, "under the text");
        assert_eq!(*at_cursor, 1, "placed at the cursor");
    }
    placed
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
    assert_eq!(path.stats.len(), fake.frames.len(), "one stat per boot frame drawn");
}

/// Every frame places its image on the spider's cell box at that moment: the cursor at the box's first row and column,
/// the image over its cells, under the text.
#[test]
fn every_frame_places_its_image_on_the_cell_box_of_its_pose() {
    let mut checked = 0;
    let mut t = 0.0;
    while t <= pose::duration_ms(ROWS) {
        let p = pose::pose_at(t, ROWS);
        let scene = spidair_boot::raster::Scene::new(COLS, ROWS, (10, 20));
        let mut fake = Fake::new((10, 20));
        let mut path = KittyPath::default();
        path.show(&mut fake, &p, COLS, ROWS).expect("show");
        if let Some(bx) = spidair_boot::raster::cell_box(&p, scene) {
            let cmds = commands(&fake.writes[0]);
            let [
                Cmd::Transmit { .. },
                Cmd::Cursor { row, col },
                Cmd::Place { cols, rows, .. },
                ..,
            ] = cmds.as_slice()
            else {
                panic!("t {t}: unexpected frame {cmds:?}");
            };
            assert_eq!(
                (*row, *col),
                (u32::from(bx.row) + 1, u32::from(bx.col) + 1),
                "t {t}: the cursor moves to the box"
            );
            assert_eq!(
                (*cols, *rows),
                (u32::from(bx.cols), u32::from(bx.rows)),
                "t {t}: the image covers the box"
            );
            checked += 1;
        }
        t += 50.0;
    }
    assert!(checked > 10, "poses with a spider were checked: {checked}");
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
    assert!(
        matches!(last_write.as_slice(), [Cmd::Delete { .. }]),
        "the final write deletes the image: {last_write:?}"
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
fn decide_ignores_a_kitty_hint_inside_tmux_or_screen() {
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |key: &str| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| (*v).to_owned())
    };
    // KITTY_WINDOW_ID is inherited by tmux from its server; TERM_PROGRAM=ghostty survives screen. A No from the probe
    // must win in both, so the probe runs although the hint is true.
    assert!(!decide(
        true,
        env(&[("KITTY_WINDOW_ID", "1"), ("TMUX", "/tmp/tmux-1/default,1,0")]),
        || Support::No
    ));
    assert!(!decide(
        true,
        env(&[("TERM_PROGRAM", "ghostty"), ("STY", "1234.pts-0")]),
        || Support::No
    ));
    assert!(decide(
        true,
        env(&[("KITTY_WINDOW_ID", "1"), ("TMUX", "/tmp/tmux-1/default,1,0")]),
        || Support::Yes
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
