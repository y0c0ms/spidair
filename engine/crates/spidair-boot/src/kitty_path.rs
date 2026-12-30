//! The kitty path of the boot animation: each boot frame's spider is one RGBA image ([`raster`]), stored with [`kitty`],
//! placed over the cells above the sheet edge and the previous frame's image deleted. The sheet strip and the rest of
//! the frame stay ratatui text. This module also decides whether the path runs: once, before the boot, with the
//! terminal's own reply ([`kitty::detect`]) unless [`kitty::kitty_hint`] already names a kitty-protocol terminal.

use std::io::{self, IsTerminal};
#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

#[cfg(unix)]
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

use super::kitty::{self, Support};
use super::model;
use super::player::Surface;
use super::pose::Pose;
use super::raster::{self, Scene};

/// How long the probe waits for the terminal's reply.
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(150);
/// The two image ids of the animation: frame `k` uses `IMAGE_IDS[k % 2]`, so the new image is stored before the old
/// one is deleted, and the ids never clash.
const IMAGE_IDS: [u32; 2] = [0x5350_0001, 0x5350_0002];
/// The placement of each frame's image (one per image).
const PLACEMENT: u32 = 1;
/// The stacking order: under text, so the blank cells and the text of the rows show over the image.
const Z_UNDER_TEXT: i32 = -1;

/// What one frame cost on the kitty path.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameStats {
    /// The rasteriser ([`raster::draw_spider`]).
    pub raster: Duration,
    /// The deflate of the RGBA bytes (zero when the frame is sent raw).
    pub compress: Duration,
    /// The bytes written for the frame, transmit, place and delete.
    pub bytes: usize,
    /// Whether the image was deflated (only when that is smaller).
    pub compressed: bool,
    /// The write to the terminal.
    pub write: Duration,
}

/// The kitty path's state across frames: the image on the screen, and the frame count.
#[derive(Debug, Default)]
pub struct KittyPath {
    shown: Option<u32>,
    frame: usize,
    /// One entry per boot frame, in order.
    pub stats: Vec<FrameStats>,
}

impl KittyPath {
    /// Shows the spider of `pose` on a screen of `cols` by `rows` cells: transmits its image, places it over its cell box
    /// and deletes the previous frame's image. Without a box (no spider on screen) it only deletes.
    ///
    /// # Errors
    /// Writing to the terminal failed.
    pub fn show(&mut self, surface: &mut impl Surface, pose: &Pose, cols: u16, rows: u16) -> io::Result<()> {
        let scene = Scene::new(cols, rows, surface.cell_px());
        let mut stat = FrameStats::default();
        let mut out = Vec::new();
        if let Some(bx) = raster::cell_box(pose, scene) {
            let id = IMAGE_IDS[self.frame % 2];
            self.frame += 1;
            let t = Instant::now();
            let rgba = raster::draw_spider(pose, &model::boot_state(pose), scene, bx);
            stat.raster = t.elapsed();
            let t = Instant::now();
            let zipped = kitty::deflate(&rgba);
            stat.compress = t.elapsed();
            stat.compressed = zipped.len() < rgba.len();
            let payload = if stat.compressed { &zipped } else { &rgba };
            let (w, h) = scene.image_px(bx);
            out.extend(kitty::transmit_data(id, w, h, payload, stat.compressed));
            out.extend(kitty::cursor_to(bx.row, bx.col));
            out.extend(kitty::place(id, PLACEMENT, bx.cols, bx.rows, Z_UNDER_TEXT));
            if let Some(prev) = self.shown.replace(id) {
                out.extend(kitty::delete(prev));
            }
        } else if let Some(prev) = self.shown.take() {
            out.extend(kitty::delete(prev));
        }
        stat.bytes = out.len();
        self.write(surface, &out, &mut stat)
    }

    /// Deletes the image on the screen, if any: the last frame is the UI alone.
    ///
    /// # Errors
    /// Writing to the terminal failed.
    pub fn clear(&mut self, surface: &mut impl Surface) -> io::Result<()> {
        let mut stat = FrameStats::default();
        let out = self.shown.take().map(kitty::delete).unwrap_or_default();
        stat.bytes = out.len();
        self.write(surface, &out, &mut stat)
    }

    fn write(&mut self, surface: &mut impl Surface, out: &[u8], stat: &mut FrameStats) -> io::Result<()> {
        if !out.is_empty() {
            let t = Instant::now();
            surface.write_raw(out)?;
            stat.write = t.elapsed();
        }
        self.stats.push(*stat);
        Ok(())
    }
}

/// Whether the kitty path runs. Off when not a terminal or `SPIDAIR_BOOT_KITTY` is `0`, `off`, `false` or `no` (any
/// case). On when [`kitty::kitty_hint`] names a kitty-protocol terminal and `TMUX`/`STY` is not set (the probe is
/// skipped). Otherwise the probe decides: only [`Support::Yes`] turns the path on; `No` and `Unknown` keep the text path.
pub fn decide(tty: bool, env: impl Fn(&str) -> Option<String>, probe: impl FnOnce() -> Support) -> bool {
    let off = env("SPIDAIR_BOOT_KITTY")
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
    if !tty || off {
        return false;
    }
    // Inside tmux or screen the kitty variables are inherited from the terminal that started the server, while graphics
    // are usually dropped: the probe decides there.
    let multiplexer = env("TMUX").is_some_and(|v| !v.is_empty()) || env("STY").is_some_and(|v| !v.is_empty());
    (!multiplexer && kitty::kitty_hint(&env)) || probe() == Support::Yes
}

/// [`decide`] for this process: the real environment, and the probe on the terminal ([`PROBE_TIMEOUT`]).
pub fn enabled_here() -> bool {
    let tty = io::stdin().is_terminal() && io::stdout().is_terminal();
    decide(tty, |key| std::env::var(key).ok(), probe_here)
}

/// The probe on this terminal. Off unix there is no non-blocking peek at the console input, so there is no probe: the
/// answer is [`Support::Unknown`] and the boot keeps the text path unless [`kitty::kitty_hint`] names a kitty terminal.
#[cfg(unix)]
fn probe_here() -> Support {
    kitty::detect(&mut Tty, PROBE_TIMEOUT)
}

#[cfg(not(unix))]
fn probe_here() -> Support {
    Support::Unknown
}

/// The terminal for the probe: the input is read only when a byte is waiting, so the probe never blocks. The reads go
/// to the descriptor, not through `std`'s buffer, so the keys typed after the reply stay in the terminal.
#[cfg(unix)]
struct Tty;

#[cfg(unix)]
impl Read for Tty {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let stdin = io::stdin();
        let mut fds = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, PollTimeout::ZERO) {
            Ok(0) => Err(io::ErrorKind::WouldBlock.into()),
            Ok(_) => nix::unistd::read(stdin.as_fd(), buf).map_err(io::Error::from),
            Err(e) => Err(io::Error::from(e)),
        }
    }
}

#[cfg(unix)]
impl Write for Tty {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        io::stdout().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stdout().flush()
    }
}
