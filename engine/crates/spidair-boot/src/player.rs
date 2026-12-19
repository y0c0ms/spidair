//! Plays the boot timeline on the UI thread: paces the frames from [`super::pose`], skips the rest on a key press,
//! applies the enable rules, and hands over to the first UI frame when the timeline ends.
//!
//! Frame `k` is due at `start + k * FRAME_CAP`. A frame that overruns its slot does not burst: the next frame goes to
//! the first slot after the draw. A frame is the app's base screen (rendered by the caller) with the scene painted
//! over the rows above the sheet edge and the base shifted down under it, the same rule as the Node launcher. Before
//! the grab (no sheet) the scene is painted over a blank screen; at the end the frame is the base alone.

use std::io::{self, IsTerminal};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyEventKind};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use spidair_anim::FRAME_CAP;

use super::glyph::GlyphTier;
use super::kitty_path::KittyPath;
use super::pose::{self, Pose};
use super::scene;
use spidair_theme::Theme;

/// Smallest terminal the animation runs in; smaller ones show the app at once.
const MIN_COLS: u16 = 50;
const MIN_ROWS: u16 = 14;

/// The timeline and its painter: the functions of [`super::pose`] and [`super::scene`], as values so tests can run the
/// loop on a stub.
#[derive(Clone, Copy)]
pub struct Boot {
    /// [`pose::duration_ms`].
    pub duration_ms: fn(u16) -> f64,
    /// [`pose::pose_at`].
    pub pose_at: fn(f64, u16) -> Pose,
    /// [`scene::paint`].
    pub paint: fn(&mut Buffer, &Pose, &Theme, GlyphTier) -> u16,
    /// The rows [`Self::paint`] returns for a pose on a screen of this height ([`scene::painted_rows`]).
    pub rows: fn(Option<f64>, u16) -> u16,
    /// The glyph tier of the scene (see [`GlyphTier`]).
    pub art: GlyphTier,
}

/// The real boot animation, with the environment's art tier.
pub const SPIDAIR: Boot = Boot {
    duration_ms: pose::duration_ms,
    pose_at: pose::pose_at,
    paint: scene::paint,
    rows: scene::painted_rows,
    art: GlyphTier::Nerd,
};

/// Where the player ends: the timeline ran out, or a key ended it early.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The timeline ran to its end; the last frame drawn is the UI.
    Played,
    /// A key press ended the boot; the UI frame is drawn. The key goes to the UI thread's loop first.
    Skipped(Event),
}

/// The terminal the player draws on and reads keys from. The real one is the app's `Term` (in spidair-tui); tests use a
/// fake with a fake clock.
pub trait Surface {
    /// The current time.
    fn now(&self) -> Instant;
    /// Columns and rows of the terminal now.
    fn size(&self) -> io::Result<(u16, u16)>;
    /// Draws one frame by calling `render` on it; the cursor is shown only when `show_cursor`.
    fn render(&mut self, show_cursor: bool, render: &mut dyn FnMut(&mut Frame<'_>)) -> io::Result<()>;
    /// Waits up to `timeout` for an event; `None` when none came.
    fn poll(&mut self, timeout: Duration) -> io::Result<Option<Event>>;
    /// Writes raw escapes (the kitty path's images) after the frame just drawn. Surfaces without graphics keep the
    /// default, which drops them: the text path never writes any.
    fn write_raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        let _ = bytes;
        Ok(())
    }
    /// The size of one cell in pixels (width, height); `(0, 0)` when the terminal does not say.
    fn cell_px(&self) -> (u16, u16) {
        (0, 0)
    }
}

/// Whether the animation runs in this process: the host allows it (`on`, its setting and `SPIDAIR_BOOT`, see
/// `spidair_tui::app::App::with_boot_animation`), a terminal on stdin and stdout, the environment allows it ([`enabled`]),
/// the terminal is big enough.
pub fn enabled_here(on: bool) -> bool {
    let tty = io::stdin().is_terminal() && io::stdout().is_terminal();
    let size = crossterm::terminal::size().unwrap_or((0, 0));
    on && enabled(tty, size, process_env)
}

fn process_env(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

/// The enable rules, decided once before anything is drawn. `size` is (columns, rows); `env` looks up a variable.
/// Off when: not a terminal; `SPIDAIR_BOOT` is `0`, `off`, `false` or `no` (any case); `NO_COLOR` is set and not
/// empty; the terminal is under 50 columns or 14 rows.
pub fn enabled(tty: bool, (cols, rows): (u16, u16), env: impl Fn(&str) -> Option<String>) -> bool {
    let off_switch = env("SPIDAIR_BOOT")
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
    let no_color = env("NO_COLOR").is_some_and(|v| !v.is_empty());
    tty && !off_switch && !no_color && cols >= MIN_COLS && rows >= MIN_ROWS
}

/// Plays `boot` on `surface`, drawing the app's base screen with `base` under it, until the timeline ends or a key
/// press skips it. The last frame drawn is the base alone, so the UI's first frame is the same buffer. With `kitty`,
/// the spider is drawn as an image ([`KittyPath`]); the text stays ratatui text. Without it, the spider is text.
///
/// # Errors
/// Reading the terminal or drawing failed.
pub fn play(
    surface: &mut impl Surface,
    boot: &Boot,
    base: &mut dyn FnMut(&mut Frame<'_>),
    theme: &Theme,
    mut kitty: Option<&mut KittyPath>,
) -> io::Result<Outcome> {
    let start = surface.now();
    let mut slot: u32 = 0;
    loop {
        if let Some(key) = wait_for(surface, start + FRAME_CAP * slot)? {
            finish(surface, base, kitty.as_deref_mut())?;
            return Ok(Outcome::Skipped(key));
        }
        let (cols, rows) = surface.size()?;
        let t_ms = surface.now().saturating_duration_since(start).as_secs_f64() * 1000.0;
        if t_ms >= (boot.duration_ms)(rows) {
            finish(surface, base, kitty.as_deref_mut())?;
            return Ok(Outcome::Played);
        }
        let pose = (boot.pose_at)(t_ms, rows);
        let launching = t_ms < pose::LAUNCH_MS;
        draw_scene(
            surface,
            boot,
            base,
            theme,
            (pose, launching),
            kitty.as_deref_mut().map(|k| (k, (cols, rows))),
        )?;
        // The first slot after this draw: a late frame is dropped, never made up for in a burst.
        let elapsed = surface.now().saturating_duration_since(start);
        slot = u32::try_from(elapsed.as_nanos() / FRAME_CAP.as_nanos())
            .unwrap_or(u32::MAX)
            .saturating_add(1);
    }
}

/// Waits for `slot`, returning the first key press that comes before it; `None` once the slot is here.
fn wait_for(surface: &mut impl Surface, slot: Instant) -> io::Result<Option<Event>> {
    loop {
        let now = surface.now();
        if now >= slot {
            return Ok(None);
        }
        if let Some(ev) = surface.poll(slot.saturating_duration_since(now))?
            && is_press(&ev)
        {
            return Ok(Some(ev));
        }
    }
}

/// Only a key press skips: releases, repeats, mouse, focus and paste are dropped.
fn is_press(ev: &Event) -> bool {
    matches!(ev, Event::Key(key) if key.kind == KeyEventKind::Press)
}

/// The final frame: the app's UI, cursor and all; on the kitty path the image is deleted.
fn finish(
    surface: &mut impl Surface,
    base: &mut dyn FnMut(&mut Frame<'_>),
    kitty: Option<&mut KittyPath>,
) -> io::Result<()> {
    surface.render(true, &mut |frame: &mut Frame<'_>| base(frame))?;
    kitty.map_or(Ok(()), |k| k.clear(surface))
}

/// One boot frame at `(pose, launching)`: `launching` is the launcher's part of the timeline, where the label shows. At
/// the end of the sheet's travel (`Some(0.0)`) it is the base alone. With `kitty` (and the screen size), the spider goes
/// to the terminal as an image after the text is drawn.
fn draw_scene(
    surface: &mut impl Surface,
    boot: &Boot,
    base: &mut dyn FnMut(&mut Frame<'_>),
    theme: &Theme,
    (pose, launching): (Pose, bool),
    kitty: Option<(&mut KittyPath, (u16, u16))>,
) -> io::Result<()> {
    let image = kitty.is_some();
    surface.render(false, &mut |frame: &mut Frame<'_>| {
        base(frame);
        if pose.sheet != Some(0.0) {
            compose(frame, boot, &pose, theme, image, launching);
        }
    })?;
    match kitty {
        Some((path, (cols, rows))) => path.show(surface, &pose, cols, rows),
        None => Ok(()),
    }
}

/// Paints the scene over the base in `frame`: the rows above the edge (and the whole screen without a sheet) are the
/// scene over blank, and the base rows move down under it. The move is a rotation of the buffer, so it copies nothing.
/// With `image`, only the sheet strip is text: the spider is the kitty image over the blank rows. While `launching` the
/// rows below the edge are blank (boot.ts `loadFrame` shows nothing under the sheet), and with a scene on row 0 the label
/// goes on row 0.
fn compose(frame: &mut Frame<'_>, boot: &Boot, pose: &Pose, theme: &Theme, image: bool, launching: bool) {
    let area = frame.area();
    let width = usize::from(area.width);
    let edge = (boot.rows)(pose.sheet, area.height);
    let buf = frame.buffer_mut();
    // Base row r moves to row r + edge: the last `edge` rows wrap to the top, and the scene is painted over them.
    buf.content.rotate_right(usize::from(edge) * width);
    for cell in &mut buf.content[..usize::from(edge) * width] {
        cell.reset();
    }
    let painted = if image {
        scene::paint_paper(buf, pose, boot.art)
    } else {
        (boot.paint)(buf, pose, theme, boot.art)
    };
    debug_assert_eq!(painted, edge, "the scene paints the rows the timeline expects");
    if launching {
        // Node draws nothing below the sheet edge until the climb: the base rows that moved under the edge are blank.
        for cell in &mut buf.content[usize::from(painted) * width..] {
            cell.reset();
        }
        if painted > 0 {
            scene::label(buf, theme);
        }
    }
}
