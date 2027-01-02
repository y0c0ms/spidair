//! The overlay panel over the chat (see [`crate::overlay`]): opened by a command, it takes every key while it is open
//! (none reaches the dialogs or the editor), the app forwards what it sends, and it closes when it says so.

use std::time::{Duration, Instant};

use crossterm::event::{KeyEvent, MouseEvent};

use super::{App, AppCommand};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::boot::glyph::GlyphTier;
use crate::component::{Component, Handled};
use crate::overlay::{Overlay, Panel, PanelOutcome, UsagePanel};
use crate::prompt_frame::icons::Glyphs;
use crate::theme::Theme;

/// The time between two redraws of the open fade.
const FADE_STEP: Duration = Duration::from_millis(40);

/// The redraws of the open fade: `FADE_STEPS` steps after the first, so the fade takes 160 ms (about).
const FADE_STEPS: u8 = 4;

/// The chat colour the fade starts from when the chat under the panel has no colour of its own (the terminal's
/// background, as the mock has it).
const CHAT: (u8, u8, u8) = (0x1f, 0x22, 0x29);

/// The open fade of an overlay: how many of its steps are drawn, and when the first one was (`None` when the fade is
/// over). Low motion (the setting) skips the fade: the panel opens at once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct OverlayFade {
    opened: Option<Instant>,
    steps: u8,
    low_motion: bool,
}

impl OverlayFade {
    /// The steps drawn so far, `0..=FADE_STEPS`; the surface is the chat colour at 0 and the surface at `FADE_STEPS`.
    pub(super) fn steps(&self) -> u8 {
        self.steps
    }

    /// The next redraw of the fade, while it runs.
    pub(super) fn next_deadline(&self) -> Option<Instant> {
        let opened = self.opened?;
        Some(opened + FADE_STEP * (u32::from(self.steps) + 1))
    }

    /// Moves the fade to `now`. True when a step was drawn since the last tick.
    pub(super) fn tick(&mut self, now: Instant) -> bool {
        let Some(opened) = self.opened else {
            return false;
        };
        let elapsed = now.saturating_duration_since(opened).as_millis() / FADE_STEP.as_millis();
        let steps = u8::try_from(elapsed).unwrap_or(u8::MAX).min(FADE_STEPS);
        if steps == self.steps {
            return false;
        }
        self.steps = steps;
        if steps == FADE_STEPS {
            self.opened = None;
        }
        true
    }

    /// A fade that is over: the panel is drawn in full.
    fn finished(low_motion: bool) -> Self {
        Self {
            opened: None,
            steps: FADE_STEPS,
            low_motion,
        }
    }
}

impl App {
    /// Opens `overlay` over the screen; its keys go to it until it closes. The panel fades in over about 160 ms, at
    /// once with low motion.
    pub fn open_overlay(&mut self, mut overlay: Overlay) {
        if let Overlay::Resume(panel) = &mut overlay {
            panel.set_wheel(self.panel.wheel);
        }
        if let Overlay::Skills(panel) = &mut overlay {
            panel.set_wheel(self.panel.wheel);
        }
        if let Overlay::Usage(panel) = &mut overlay {
            panel.set_wheel(self.panel.wheel);
        }
        self.overlay = Some(overlay);
        let low_motion = self.overlay_fade.low_motion;
        self.overlay_fade = if low_motion {
            OverlayFade::finished(low_motion)
        } else {
            OverlayFade {
                opened: Some(Instant::now()),
                steps: 0,
                low_motion,
            }
        };
        self.dirty = true;
    }

    /// The `/usage` answer has arrived: its popup waits until no question and no other panel is in front.
    pub(super) fn set_usage(&mut self, providers: Vec<crate::overlay::usage::UsageProvider>) {
        if matches!(self.overlay, Some(Overlay::Usage(_))) {
            self.overlay = None;
        }
        let ascii = self.glyph_tier == GlyphTier::Ascii;
        self.usage_waiting = Some(UsagePanel::new(providers, ascii));
    }

    /// Opens the waiting `/usage` popup when the screen is free. A question that comes while it is open goes in front of
    /// it (the popup would take the question's keys and hide it) and it comes back after the answer; the keys typed just
    /// then are held as for a question that comes while the user types, so an Enter meant to close the popup answers
    /// nothing.
    pub(super) fn place_usage(&mut self, now: Instant) {
        if self.dialogs.is_empty() {
            if self.overlay.is_none()
                && let Some(panel) = self.usage_waiting.take()
            {
                self.open_overlay(Overlay::Usage(panel));
            }
        } else if matches!(self.overlay, Some(Overlay::Usage(_)))
            && let Some(Overlay::Usage(panel)) = self.overlay.take()
        {
            self.usage_waiting = Some(panel);
            self.last_typed = Some(now);
            self.dirty = true;
        }
    }

    /// Low motion on or off (the setting). On, an open panel is drawn at once, with no fade; the default is off.
    pub fn set_low_motion(&mut self, on: bool) {
        self.overlay_fade.low_motion = on;
        if on {
            self.overlay_fade = OverlayFade::finished(true);
        }
        self.dirty = true;
    }

    /// The host's answer to the `/resume` panel: the data it read, or the result of a delete. Other panels (or no
    /// panel) ignore it.
    pub(super) fn set_resume(&mut self, data: crate::overlay::resume::ResumeData) {
        use crate::overlay::Overlay;
        if let Some(Overlay::Resume(panel)) = self.overlay.as_mut() {
            panel.set_data(data);
            self.dirty = true;
        }
        self.resume_requests();
    }

    /// The host's answer to the `/mcp` panel: its rows and the notice of its last action. Other panels (or no panel)
    /// ignore it.
    pub(super) fn set_mcp(&mut self, data: crate::overlay::mcp::McpData) {
        if let Some(Overlay::Mcp(panel)) = self.overlay.as_mut() {
            panel.set_data(data);
            self.dirty = true;
        }
    }

    /// The host's answer to the `/skills` panel: the skills and the shop, with a note. Other panels ignore it.
    pub(super) fn set_skills(&mut self, data: crate::overlay::skills::SkillsData) {
        if let Some(Overlay::Skills(panel)) = self.overlay.as_mut() {
            panel.set_data(data);
            self.dirty = true;
        }
    }

    /// The host's answer to a `/import-providers` step: the open panel takes it. Other panels ignore it.
    pub(super) fn set_import(&mut self, update: crate::overlay::import::ImportUpdate) {
        if let Some(Overlay::Import(panel)) = self.overlay.as_mut() {
            panel.update(update);
        }
    }

    /// The tab of the open `/resume` panel; `None` when another panel (or none) is open. For tests.
    #[doc(hidden)]
    #[must_use]
    pub fn overlay_resume_tab(&self) -> Option<crate::overlay::resume::Tab> {
        match &self.overlay {
            Some(Overlay::Resume(panel)) => Some(panel.tab()),
            _ => None,
        }
    }

    /// The answer to a `/model` panel refresh: the data goes to the commands (the next `/model` sees it) and to the
    /// open panel, which keeps the highlighted model when it still exists.
    ///
    /// An answer older than the one already applied is dropped: two refreshes run on tasks of their own (the start's
    /// own fill, Ctrl+R) and may answer in either order, and the newer read's list must not be put back to the older
    /// one's — an older answer also never replaces the catalogue the `subagent` tool reads (the host drops it too).
    pub(super) fn models_refreshed(&mut self, refresh: crate::commands::ModelRefresh) {
        if refresh.generation < self.models_generation {
            return;
        }
        self.models_generation = refresh.generation;
        self.commands.models.clone_from(&refresh.models);
        self.commands.provider_errors.clone_from(&refresh.errors);
        self.commands.model_sources.clone_from(&refresh.sources);
        if let Some(Overlay::Model(panel)) = self.overlay.as_mut() {
            panel.apply_refresh_from(refresh.models, refresh.errors, refresh.sources);
        }
        self.dirty = true;
    }

    /// True while an overlay panel is open.
    pub fn overlay_open(&self) -> bool {
        self.overlay.is_some()
    }

    /// A key while the overlay is open: the panel takes it. Returns what the panel sent to the host, if anything.
    pub(super) fn overlay_key(&mut self, key: KeyEvent) -> Option<AppCommand> {
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.handle_key(key);
        }
        self.dirty = true;
        self.overlay_outcome()
    }

    /// Pasted text while the overlay is open: the panel takes it.
    pub(super) fn overlay_paste(&mut self, text: &str, now: Instant) -> Option<AppCommand> {
        if self
            .overlay
            .as_mut()
            .is_some_and(|open| open.handle_paste(text) == Handled::Ignored)
        {
            self.not_pasted("this panel takes no text", now);
        }
        self.dirty = true;
        self.overlay_outcome()
    }

    /// A mouse event while the overlay is open: the panel takes it, the chat does not scroll under it.
    pub(super) fn overlay_mouse(&mut self, m: MouseEvent) -> Option<AppCommand> {
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.handle_mouse(m);
        }
        self.dirty = true;
        self.overlay_outcome()
    }

    /// Paints the open overlay over `area` (the whole frame) and says whether one was open. The overlay is passed on
    /// its own so the caller can hold the theme and the buffer. `fade` is the open fade's step: the surface is blended
    /// from the chat colour. `glyphs` is the prompt's set (the overlay's edge bar). No drop shadow: a terminal can only
    /// darken whole cells, which reads as a bar, not a shadow.
    pub(super) fn paint_overlay(
        overlay: &mut Option<Overlay>,
        fade: u8,
        glyphs: &Glyphs,
        area: Rect,
        buf: &mut Buffer,
        theme: &Theme,
    ) -> bool {
        let Some(overlay) = overlay.as_mut() else {
            return false;
        };
        let surface = crate::overlay::surface(&|key: &str| std::env::var(key).ok(), theme.light);
        let rect = crate::overlay::frame_rect(overlay, area);
        let chat = chat_colour(buf, rect.x, rect.y, theme.light);
        let surface = surface.map(|s| fade_surface(chat, s, fade));
        crate::overlay::draw(overlay, area, buf, theme, surface, glyphs);
        true
    }

    /// Takes what the open overlay asks for, in order: a close drops it, a command goes to the host (the panel stays
    /// open unless a close follows it in the same key).
    pub(super) fn overlay_outcome(&mut self) -> Option<AppCommand> {
        let mut command = None;
        while let Some(outcome) = self.overlay.as_mut().and_then(Overlay::take_outcome) {
            self.dirty = true;
            match outcome {
                PanelOutcome::Close => self.overlay = None,
                PanelOutcome::Send(sent) => command = Some(self.sent(sent)),
                PanelOutcome::SendAndClose(sent) => {
                    self.overlay = None;
                    command = Some(self.sent(sent));
                }
                PanelOutcome::RunCommand(line) => {
                    self.overlay = None;
                    command = self.run_command(line, Instant::now()).or(command);
                }
            }
        }
        command
    }
}

/// The colour of the chat at `(x, y)`: its background when it has one, else the chat colour (white in a `light` theme).
fn chat_colour(buf: &Buffer, x: u16, y: u16, light: bool) -> (u8, u8, u8) {
    match buf.cell((x, y)).map(|c| c.bg) {
        Some(Color::Rgb(red, green, blue)) => (red, green, blue),
        _ if light => (0xff, 0xff, 0xff),
        _ => CHAT,
    }
}

/// The surface at fade step `step`: from the chat colour (step 0) to the surface (`FADE_STEPS`), channel by channel.
/// A surface that is not a truecolour has no steps and is drawn as it is.
fn fade_surface(chat: (u8, u8, u8), surface: Color, step: u8) -> Color {
    let Color::Rgb(r, g, b) = surface else {
        return surface;
    };
    let mix = |from: u8, to: u8| {
        let (from, to, step, steps) = (u16::from(from), u16::from(to), u16::from(step), u16::from(FADE_STEPS));
        u8::try_from((from * (steps - step) + to * step) / steps).unwrap_or(u8::MAX)
    };
    Color::Rgb(mix(chat.0, r), mix(chat.1, g), mix(chat.2, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fade_steps_follow_the_clock_and_ends_at_160_ms() {
        let t0 = Instant::now();
        let mut fade = OverlayFade {
            opened: Some(t0),
            steps: 0,
            low_motion: false,
        };
        assert_eq!(fade.next_deadline(), Some(t0 + Duration::from_millis(40)));
        assert!(!fade.tick(t0 + Duration::from_millis(39)), "no step before 40 ms");
        assert!(fade.tick(t0 + Duration::from_millis(40)));
        assert_eq!(fade.steps(), 1);
        assert!(fade.tick(t0 + Duration::from_millis(100)));
        assert_eq!(fade.steps(), 2, "a late tick takes the steps it is owed");
        assert!(fade.tick(t0 + Duration::from_millis(170)));
        assert_eq!(fade.steps(), FADE_STEPS);
        assert_eq!(fade.next_deadline(), None, "over: nothing more to wake for");
        assert!(!fade.tick(t0 + Duration::from_millis(300)));
    }

    #[test]
    fn the_surface_blends_from_the_chat_colour() {
        let chat = (31, 34, 41);
        let surface = Color::Rgb(38, 42, 52);
        assert_eq!(fade_surface(chat, surface, 0), Color::Rgb(31, 34, 41));
        assert_eq!(fade_surface(chat, surface, 2), Color::Rgb(34, 38, 46));
        assert_eq!(fade_surface(chat, surface, FADE_STEPS), surface);
        assert_eq!(
            fade_surface(chat, Color::Indexed(236), 0),
            Color::Indexed(236),
            "no steps without a truecolour"
        );
    }
}
