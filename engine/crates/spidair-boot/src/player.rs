//! Plays the boot timeline: paces the frames from [`super::pose`], keeps what is typed, skips the rest on a key press,
//! applies the enable rules, and hands over to the first UI frame. The animation covers the start's loading and never adds
//! to it: it plays while the app loads, and once the app is ready it goes to its ending (see [`Show`]).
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

/// The pose at a time of a start, when its app was ready, and the rows of the terminal (see [`pose::pose_while`]).
pub type PoseWhile = fn(f64, Option<f64>, u16) -> Option<(Pose, bool)>;

/// The timeline and its painter: the functions of [`super::pose`] and [`super::scene`], as values so tests can run the
/// loop on a stub.
#[derive(Clone, Copy)]
pub struct Boot {
    /// [`pose::pose_while`].
    pub pose_while: PoseWhile,
    /// [`scene::paint`].
    pub paint: fn(&mut Buffer, &Pose, &Theme, GlyphTier) -> u16,
    /// The rows [`Self::paint`] returns for a pose on a screen of this height ([`scene::painted_rows`]).
    pub rows: fn(Option<f64>, u16) -> u16,
    /// The glyph tier of the scene (see [`GlyphTier`]).
    pub art: GlyphTier,
}

/// The real boot animation, with the environment's art tier.
pub const SPIDAIR: Boot = Boot {
    pose_while: pose::pose_while,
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

/// Plays `boot` on `surface` over the app's base screen, which is ready: [`Show::end`] from the first frame on.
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
    let mut show = Show::new(
        *boot,
        theme.clone(),
        kitty.as_deref_mut().map(std::mem::take),
        surface.now(),
    );
    let typed = show.end(surface, base);
    if let (Some(path), Some(used)) = (kitty, show.kitty) {
        *path = used;
    }
    Ok(typed?.into_iter().next().map_or(Outcome::Played, Outcome::Skipped))
}

/// One start's animation. It plays for as long as the app loads ([`Show::load_frame`], on a thread of its own), then goes to
/// its ending over the app's first screen ([`Show::end`], on the UI thread). What is typed meanwhile is kept for the app.
pub struct Show {
    boot: Boot,
    theme: Theme,
    /// The spider is drawn as an image ([`KittyPath`]); the text stays ratatui text. `None`: the spider is text.
    kitty: Option<KittyPath>,
    start: Instant,
    /// The next frame's slot: frame `k` is due at `start + k * FRAME_CAP`.
    slot: u32,
    /// The keys and pastes that came, in order.
    typed: Vec<Event>,
    /// A key was pressed: the app shows as soon as it is ready.
    skipped: bool,
    /// The launcher's label while the start ends: its own, or none after the frames of the load named a step.
    end_label: &'static str,
}

impl Show {
    /// A start that begins at `now`.
    pub fn new(boot: Boot, theme: Theme, kitty: Option<KittyPath>, now: Instant) -> Self {
        Self {
            boot,
            theme,
            kitty,
            start: now,
            slot: 0,
            typed: Vec::new(),
            skipped: false,
            end_label: scene::LABEL,
        }
    }

    /// The next frame of a start whose app still loads, at its slot: the scene over a blank screen, with `label` in its
    /// corner. A key does not end it (there is nothing to show yet); it is kept.
    ///
    /// # Errors
    /// Reading the terminal or drawing failed.
    pub fn load_frame(&mut self, surface: &mut impl Surface, label: &str) -> io::Result<()> {
        while self.key_before_slot(surface)? {}
        if label != scene::LABEL {
            self.end_label = "";
        }
        self.draw(surface, None, &mut |_| {}, label).map(|_| ())
    }

    /// The keys and pastes that came so far, in order.
    pub fn typed(&self) -> &[Event] {
        &self.typed
    }

    /// Stops the animation where it is, for another picture of the same start: its image goes, and what was typed so far is
    /// returned.
    ///
    /// # Errors
    /// Drawing failed.
    pub fn abandon(&mut self, surface: &mut impl Surface) -> io::Result<Vec<Event>> {
        if let Some(kitty) = &mut self.kitty {
            kitty.clear(surface)?;
        }
        Ok(std::mem::take(&mut self.typed))
    }

    /// Ends the start over the app's screen, which `base` draws: what is left of the timeline goes by in
    /// [`pose::ENDING_MS`], or at once after a key. The last frame drawn is the base alone, so the UI's first frame is the
    /// same buffer. Returns what was typed since the start, for the app.
    ///
    /// # Errors
    /// Reading the terminal or drawing failed.
    pub fn end(&mut self, surface: &mut impl Surface, base: &mut dyn FnMut(&mut Frame<'_>)) -> io::Result<Vec<Event>> {
        let ready = surface.now().saturating_duration_since(self.start);
        while !self.skipped && !self.key_before_slot(surface)? {
            if !self.draw(surface, Some(ready), base, self.end_label)? {
                break;
            }
        }
        surface.render(true, &mut |frame: &mut Frame<'_>| base(frame))?;
        if let Some(kitty) = &mut self.kitty {
            kitty.clear(surface)?;
        }
        Ok(std::mem::take(&mut self.typed))
    }

    /// Draws the pose of now and moves on to the next slot; `false` (and nothing drawn) when the start is over.
    fn draw(
        &mut self,
        surface: &mut impl Surface,
        ready: Option<Duration>,
        base: &mut dyn FnMut(&mut Frame<'_>),
        label: &str,
    ) -> io::Result<bool> {
        let millis = |d: Duration| d.as_secs_f64() * 1000.0;
        let (cols, rows) = surface.size()?;
        let t = surface.now().saturating_duration_since(self.start);
        let Some((pose, launching)) = (self.boot.pose_while)(millis(t), ready.map(millis), rows) else {
            return Ok(false);
        };
        let (boot, theme, image) = (&self.boot, &self.theme, self.kitty.is_some());
        surface.render(false, &mut |frame: &mut Frame<'_>| {
            base(frame);
            if pose.sheet != Some(0.0) {
                compose(frame, boot, &pose, theme, image, launching.then_some(label));
            }
        })?;
        if let Some(kitty) = &mut self.kitty {
            kitty.show(surface, &pose, cols, rows)?;
        }
        // The first slot after this draw: a late frame is dropped, never made up for in a burst.
        let elapsed = surface.now().saturating_duration_since(self.start);
        self.slot = u32::try_from(elapsed.as_nanos() / FRAME_CAP.as_nanos())
            .unwrap_or(u32::MAX)
            .saturating_add(1);
        Ok(true)
    }

    /// Waits for the next slot and keeps what is typed; `true` when a key was pressed before the slot.
    fn key_before_slot(&mut self, surface: &mut impl Surface) -> io::Result<bool> {
        let slot = self.start + FRAME_CAP * self.slot;
        loop {
            let now = surface.now();
            if now >= slot {
                return Ok(false);
            }
            let Some(ev) = surface.poll(slot.saturating_duration_since(now))? else {
                continue;
            };
            let key = is_press(&ev);
            if key || matches!(ev, Event::Paste(_)) {
                self.typed.push(ev);
            }
            if key {
                self.skipped = true;
                return Ok(true);
            }
        }
    }
}

/// Only a key press skips: releases, repeats, mouse, focus and paste are dropped.
fn is_press(ev: &Event) -> bool {
    matches!(ev, Event::Key(key) if key.kind == KeyEventKind::Press)
}

/// Paints the scene over the base in `frame`: the rows above the edge (and the whole screen without a sheet) are the
/// scene over blank, and the base rows move down under it. The move is a rotation of the buffer, so it copies nothing.
/// With `image`, only the sheet strip is text: the spider is the kitty image over the blank rows. While the launcher holds
/// the screen (`label`) the rows below the edge are blank (boot.ts `loadFrame` shows nothing under the sheet), and with a
/// scene on row 0 the label goes on row 0.
fn compose(frame: &mut Frame<'_>, boot: &Boot, pose: &Pose, theme: &Theme, image: bool, label: Option<&str>) {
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
    if let Some(label) = label {
        // Node draws nothing below the sheet edge until the climb: the base rows that moved under the edge are blank.
        for cell in &mut buf.content[usize::from(painted) * width..] {
            cell.reset();
        }
        if painted > 0 {
            scene::label(buf, theme, label);
        }
    }
}
