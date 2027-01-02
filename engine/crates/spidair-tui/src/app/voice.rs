//! The app's side of the voice panel: the state the panel keeps, its keys and mouse (the chords of
//! [`crate::voice::keys`], the hit areas of [`crate::voice::controls`]), the events the helper sends in, and the paint
//! of the panel and the round button (see [`crate::voice::render`]).

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::prompt::LOCAL_PROVIDERS;
use super::{App, AppCommand};
use crate::boot::glyph::GlyphTier;
use crate::theme::Theme;
use crate::voice::Speed;
use crate::voice::VoiceCommand;
use crate::voice::controls::{Controls, Hit, SpeedSetter};
use crate::voice::keys::{self, Focus, VoiceKey};
use crate::voice::render::{self, BUTTON_WIDTH, NOTICE_ROWS};
use crate::voice::strip::{SpeechEvent, VoiceStrip};

/// The panel's state inside the app.
#[derive(Debug, Clone, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "four unrelated facts, each read on its own"
)]
pub(super) struct VoiceUi {
    /// The reducer: the call, the live line and the agent's text.
    pub(super) strip: VoiceStrip,
    /// The speed and the picker, and the hit areas of the last frame.
    pub(super) controls: Controls,
    /// The last frame drew the panel (it had rows): an idle panel asks for no wake-up (VM-194).
    pub(super) drawn: bool,
    /// Voice is configured (both endpoints set): the round button shows at the prompt's end with voice off.
    pub(super) configured: bool,
    /// The second and the word of the reply the last frame showed.
    shown: Option<(u64, usize)>,
    /// The terminal was asked to report every move of the pointer.
    moves: bool,
    /// Hold to speak: the recording and its sign.
    pub(super) hold: crate::voice::hold::Hold,
    /// Hold to speak can work here: its button shows.
    pub(super) hold_ready: bool,
    /// The command the last key or click asked of the host (taken by the caller at once, see `take_voice_command`).
    pub(super) outbox: Option<VoiceCommand>,
}

/// Where a picked speed goes: the host, which speaks the next sentence at it. Saving it to `voice.speed` is the settings'
/// job; until then the speed holds for this run.
struct SpeedSink<'a>(&'a mut Option<VoiceCommand>);

impl SpeedSetter for SpeedSink<'_> {
    fn set_speed(&mut self, speed: Speed) {
        *self.0 = Some(VoiceCommand::Speed(speed));
    }
}

/// What of the panel moves with the clock alone: the second of the elapsed time and the word being said.
fn clock_of(strip: &VoiceStrip, now: Instant) -> (u64, usize) {
    (strip.elapsed(now).as_secs(), strip.spoken_at(now))
}

impl App {
    /// The voice strip's state.
    #[must_use]
    pub fn voice(&self) -> &VoiceStrip {
        &self.voice.strip
    }

    /// The voice controls: the speed and the picker.
    #[must_use]
    pub fn voice_controls(&self) -> &Controls {
        &self.voice.controls
    }

    /// The command the last voice key or click asked of the host, if any; the caller sends it on the command channel.
    pub(super) fn take_voice_command(&mut self) -> Option<VoiceCommand> {
        self.voice.outbox.take()
    }

    /// A speed picked here: the host is told, and the highlight goes at it from now on.
    fn pick_speed(&mut self, speed: Speed, now: Instant) {
        self.voice.controls.pick(speed, &mut SpeedSink(&mut self.voice.outbox));
        self.voice.strip.apply(SpeechEvent::Speed(speed), now);
    }

    /// The terminal modes to write after a frame: with voice on every move of the pointer is reported, so the panel's
    /// buttons can show it. `rewritten`: the frame's other bytes turned those reports off.
    pub(super) fn voice_mouse_modes(&mut self, rewritten: bool) -> &'static [u8] {
        let on = self.voice.strip.is_on();
        let was = std::mem::replace(&mut self.voice.moves, on);
        if on && (!was || rewritten) {
            b"\x1b[?1003h"
        } else if !on && was && !self.shows_picture() {
            b"\x1b[?1003l\x1b[?1002h"
        } else {
            b""
        }
    }

    /// A voice event (from the helper, or a test) at `now`.
    pub fn voice_event(&mut self, event: SpeechEvent, now: Instant) {
        if let SpeechEvent::Speed(speed) = event {
            self.voice.controls.show_speed(speed);
        }
        match &event {
            SpeechEvent::Question(status) => self.approval_voice(|dialog| dialog.set_voice_status(status.clone())),
            SpeechEvent::Hearing(hearing) => self.approval_voice(|dialog| dialog.set_hearing(*hearing)),
            _ => {}
        }
        self.voice.strip.apply(event, now);
        self.dirty = true;
        if !self.voice.strip.is_on() {
            // The picker goes with the panel: hidden, it would still take the arrows, Enter and Esc.
            self.voice.controls.close_picker();
            return;
        }
        // Whichever way voice turned on (the key, `voice.startWithVoice`), a remote provider is named, once per session
        // (VM-98). The provider may be known only after the start.
        let provider = self
            .footer
            .data
            .provider
            .as_deref()
            .filter(|p| !LOCAL_PROVIDERS.contains(p));
        self.voice.strip.remote_note(provider);
    }

    /// Whether the panel shows an older second, or an older word of the reply, than `now` has.
    pub(super) fn voice_moved(&self, now: Instant) -> bool {
        self.voice.drawn && self.voice.strip.is_on() && self.voice.shown != Some(clock_of(&self.voice.strip, now))
    }

    /// The rows the panel takes above the prompt on a `width` by `height` screen: the status line and the box (as tall
    /// as its text) while voice is on, the status line alone when voice is off and a notice shows, else none.
    pub(super) fn voice_height(&self, width: u16, height: u16) -> u16 {
        if self.voice.strip.is_on() {
            let view = render::View {
                strip: &self.voice.strip,
                controls: &self.voice.controls,
                glyphs: render::PanelGlyphs::of(self.glyph_tier),
                now: self.draw_clock.unwrap_or_else(Instant::now),
            };
            // The sign of hold to speak has two rows: the status line's, and one more.
            render::panel_rows(view, &self.theme, width, height) + u16::from(self.voice.hold.shows())
        } else if self.voice.hold.shows() {
            crate::voice::hold_render::ROWS
        } else if self.voice.strip.has_notice() {
            NOTICE_ROWS
        } else {
            0
        }
    }

    /// The wake-up the panel asks for (VM-194): with voice on and the panel drawn, the next whole second, for the call
    /// row's elapsed time. Voice off, or a panel with no rows, asks for none.
    pub(super) fn voice_deadline(&self, now: Instant) -> Option<Instant> {
        if !self.voice.strip.is_on() || !self.voice.drawn {
            return None;
        }
        let into_second = self.voice.strip.elapsed(now).subsec_nanos();
        let rest = Duration::from_secs(1).saturating_sub(Duration::from_nanos(u64::from(into_second)));
        // A sentence playing at a known pace moves the highlighted word: wake up often enough to follow it.
        let rest = if self.voice.strip.is_pacing() {
            rest.min(Duration::from_millis(120))
        } else {
            rest
        };
        Some(now + rest)
    }

    /// Paints the panel into `panel` and the round button at the right end of the prompt line (`prompt`, the full
    /// width), and keeps the hit areas for the next click. The round button is drawn only when `round` (the prompt line
    /// is shown, VM-48), with voice off as well as on.
    pub(super) fn paint_voice(
        ui: &mut VoiceUi,
        (panel, prompt): (Rect, Rect),
        buf: &mut Buffer,
        theme: &Theme,
        now: Instant,
        (round, tier): (bool, GlyphTier),
    ) {
        let glyphs = render::PanelGlyphs::of(tier);
        let mut hits = Vec::new();
        ui.drawn = panel.height > 0;
        ui.shown = Some(clock_of(&ui.strip, now));
        if ui.drawn && ui.strip.is_on() {
            let view = render::View {
                strip: &ui.strip,
                controls: &ui.controls,
                glyphs,
                now,
            };
            hits = render::paint(panel, buf, theme, view);
        } else if ui.drawn
            && let Some(notice) = ui.strip.live_line(now)
        {
            // Voice off: the notice alone, one line, no controls (they would be clickable with nothing behind them).
            buf.set_stringn(
                panel.x,
                panel.y,
                &notice,
                usize::from(panel.width),
                theme.fg(crate::theme::Token::Warning),
            );
        }
        if round {
            let row = if prompt.height >= 2 { prompt.y + 1 } else { prompt.y };
            let width = BUTTON_WIDTH.min(prompt.width);
            let area = Rect::new(prompt.right().saturating_sub(width), row, width, 1);
            hits.push(render::paint_round(area, buf, theme, ui.strip.is_on(), glyphs));
        }
        ui.controls.set_hits(hits);
    }

    /// The open speed picker, painted after the panel and the hold sign so that neither covers it, at the speed button;
    /// on a panel too short or narrow to show the button, at the right end of the panel's rows.
    pub(super) fn paint_speed_picker(&mut self, panel: Rect, buf: &mut Buffer) {
        if !self.voice.strip.is_on() || !self.voice.controls.picker_open() {
            return;
        }
        let button = self.voice.controls.hits().iter().find(|(_, hit)| *hit == Hit::Speed);
        let bottom = Rect::new(panel.x, panel.bottom().saturating_sub(1), panel.width, 1);
        let anchor = button.map_or(bottom, |(area, _)| *area);
        let mut hits = Vec::new();
        render::paint_picker(anchor, buf, &self.theme, &self.voice.controls, &mut hits);
        for (area, hit) in hits {
            self.voice.controls.add_hit(area, hit);
        }
    }

    /// A key the voice panel takes before the prompt (VM-95): the picker's keys while it is open, then the chords. The
    /// keys wait while another box has them (a dialog, the overlay, the side column, the find bar), the picker and the
    /// chords alike, so Esc, the arrows and Enter go to that box. `true` when the key was used.
    pub(super) fn voice_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        if self.keys_elsewhere() {
            return false;
        }
        if keys::strip_takes_key(Focus::Strip, self.voice.controls.picker_open(), key) {
            match key.code {
                KeyCode::Esc => self.voice.controls.close_picker(),
                KeyCode::Up | KeyCode::Left => self.voice.controls.move_highlight(-1),
                KeyCode::Down | KeyCode::Right => self.voice.controls.move_highlight(1),
                _ => {
                    let value = self.voice.controls.highlight();
                    self.pick_speed(value, now);
                }
            }
            self.dirty = true;
            return true;
        }
        let Some(chord) = keys::voice_key(key) else {
            return false;
        };
        match chord {
            VoiceKey::Toggle => self.voice_toggle(now),
            VoiceKey::Speed | VoiceKey::Mute | VoiceKey::Stop if !self.voice.strip.is_on() => return false,
            VoiceKey::Speed => self.voice.controls.toggle_picker(),
            VoiceKey::Mute => self.voice_mute(now),
            VoiceKey::Stop => self.voice_stop(now),
        }
        self.dirty = true;
        true
    }

    /// Voice on or off: the round button's action (VM-48).
    fn voice_toggle(&mut self, now: Instant) {
        let on = !self.voice.strip.is_on();
        self.voice_event(SpeechEvent::Power(on), now);
        self.voice.outbox = Some(if on { VoiceCommand::On } else { VoiceCommand::Off });
    }

    /// Mute or unmute the mic: the strip's state, and the host stops the frames while muted.
    fn voice_mute(&mut self, now: Instant) {
        let muted = !self.voice.strip.muted();
        self.voice_event(SpeechEvent::Muted(muted), now);
        self.voice.outbox = Some(VoiceCommand::Mute(muted));
    }

    /// Esc while a reply is read out: one press ends the reading, and does nothing else (operator, 2026-12-28).
    pub(super) fn end_reading(&mut self, now: Instant) -> Option<AppCommand> {
        if !self.voice.strip.is_reading() {
            return None;
        }
        self.last_escape = None;
        self.voice_stop(now);
        self.take_voice_command().map(AppCommand::Voice)
    }

    /// Stop speaking: the strip shows "Interrupted", and the host drops the rest of the answer.
    fn voice_stop(&mut self, now: Instant) {
        self.voice_event(SpeechEvent::Interrupted, now);
        self.voice.outbox = Some(VoiceCommand::Stop);
    }

    /// A mouse press on the round button or a control of the panel (from the last frame). `true` when it was one. A
    /// dialog or the overlay in front takes the press first (the same guard as the keys' dialog and overlay).
    pub(super) fn voice_mouse(&mut self, m: MouseEvent, now: Instant) -> bool {
        if !self.dialogs.is_empty() || self.overlay.is_some() {
            self.dirty |= self.voice.controls.point(None, None);
            return false;
        }
        let under = self.voice.controls.hit_at(m.column, m.row);
        match m.kind {
            // The pointer only changes the look: the event goes on to whatever else wants it.
            MouseEventKind::Moved | MouseEventKind::Up(MouseButton::Left) => {
                self.dirty |= self.voice.controls.point(under, None);
                return false;
            }
            MouseEventKind::Down(MouseButton::Left) => {}
            _ => return false,
        }
        let Some(hit) = under else {
            return false;
        };
        self.voice.controls.point(under, under);
        match hit {
            Hit::Hold => return false,
            Hit::Round => self.voice_toggle(now),
            Hit::Mute => self.voice_mute(now),
            Hit::Stop => self.voice_stop(now),
            Hit::Speed => self.voice.controls.toggle_picker(),
            Hit::Pick(speed) => self.pick_speed(speed, now),
        }
        self.dirty = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    use crate::theme::Token;
    use crossterm::event::KeyModifiers;
    use ratatui::style::{Color, Modifier};

    use super::*;
    use crate::app::UiRequest;
    use crate::commands::CommandData;
    use crate::overlay::{ModelPanel, Overlay};
    use crate::voice::VoiceState;
    use crate::voice::status::remote_note_text;

    /// A state the test sets up on the app.
    type Set = fn(&mut App, Instant);

    /// A fresh app drawn on a `width` by `height` screen at `t0`, with voice on or off.
    fn drawn_app(t0: Instant, on: bool, width: u16, height: u16) -> App {
        let mut app = App::new(Theme::default());
        if on {
            app.voice_event(SpeechEvent::Power(true), t0);
        }
        let mut term = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
        term.draw(|frame| app.draw(frame)).expect("draw");
        app
    }

    /// The wake-ups the panel asks for in the five seconds after `t0`, as the run loop would take them: each request
    /// is the next one after the last.
    fn requests_in_five_seconds(app: &App, t0: Instant) -> usize {
        let end = t0 + Duration::from_secs(5);
        let mut at = t0;
        let mut count = 0;
        while let Some(next) = app.voice_deadline(at).filter(|next| *next <= end) {
            count += 1;
            at = next;
        }
        count
    }

    #[test]
    fn vm194_panel_idle_when_off_or_hidden() {
        let t0 = Instant::now();
        // Voice off: no panel rows, no wake-up.
        let off = drawn_app(t0, false, 100, 30);
        assert!(!off.voice.drawn, "voice off draws no panel");
        assert_eq!(requests_in_five_seconds(&off, t0), 0, "voice off: no periodic redraw");
        // Voice on and the panel drawn: the elapsed time ticks once a second (the control of the count above).
        let shown = drawn_app(t0, true, 100, 30);
        assert!(shown.voice.drawn, "voice on draws the panel at 100 by 30");
        assert_eq!(
            requests_in_five_seconds(&shown, t0),
            5,
            "voice on and shown: one wake-up a second"
        );
        // Voice on but the panel hidden: a screen with no rows left for it draws none, so it asks for none.
        let hidden = drawn_app(t0, true, 100, 3);
        assert!(!hidden.voice.drawn, "a 3-row screen leaves the panel no rows");
        assert_eq!(
            requests_in_five_seconds(&hidden, t0),
            0,
            "voice on, panel hidden: no periodic redraw"
        );
    }

    /// Alt+`letter` through the app's voice key, as the key handler calls it. `true` when the voice handler took it.
    fn alt(app: &mut App, letter: char, now: Instant) -> bool {
        app.voice_key(KeyEvent::new(KeyCode::Char(letter), KeyModifiers::ALT), now)
    }

    /// The cell where `needle` is drawn on a 100 by 30 screen, after a draw (so the hit areas are the last frame's).
    fn cell_of(app: &mut App, needle: &str) -> (u16, u16) {
        let mut term = Terminal::new(TestBackend::new(100, 30)).expect("test terminal");
        term.draw(|frame| app.draw(frame)).expect("draw");
        let buf = term.backend().buffer().clone();
        (0..30)
            .find_map(|y| {
                let row: String = (0..100).map(|x| buf[(x, y)].symbol()).collect();
                let byte = row.find(needle)?;
                Some((u16::try_from(row.get(..byte)?.chars().count()).ok()?, y))
            })
            .unwrap_or_else(|| panic!("{needle} is on screen"))
    }

    /// Every speed is on a `width` by `height` screen, where it says, and a click on it picks it.
    fn every_speed_can_be_clicked(app: &mut App, width: u16, height: u16, what: &str) {
        let t0 = Instant::now();
        let mut term = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
        for speed in Speed::PICKER {
            app.voice.controls.open_picker();
            term.draw(|frame| app.draw(frame)).expect("draw");
            let cells: Vec<(u16, u16)> = (0..height)
                .flat_map(|y| (0..width).map(move |x| (x, y)))
                .filter(|&(x, y)| app.voice.controls.hit_at(x, y) == Some(Hit::Pick(speed)))
                .collect();
            let buf = term.backend().buffer();
            let shown: String = cells.iter().map(|&c| buf[c].symbol()).collect();
            assert_eq!(shown, format!(" {} ", speed.label()), "{what} {width}x{height}");
            let (x, y) = cells[0];
            app.voice_mouse(press_at(x, y), t0);
            assert_eq!(app.voice_controls().speed(), speed, "{what} {width}x{height}");
            assert!(!app.voice_controls().picker_open(), "{what} {width}x{height}");
        }
        // The keys: Alt+S opens at the speed in use (2x, the last one picked), Left and Enter pick the one before it.
        assert!(app.voice_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::ALT), t0));
        assert!(app.voice_key(KeyEvent::from(KeyCode::Left), t0));
        term.draw(|frame| app.draw(frame)).expect("draw");
        assert!(app.voice_key(KeyEvent::from(KeyCode::Enter), t0));
        assert_eq!(
            app.voice_controls().speed(),
            Speed::PICKER[3],
            "{what} {width}x{height}"
        );
    }

    /// The cells the open picker's values take on screen, as `(x, y)`.
    fn picker_cells(app: &App, width: u16, height: u16) -> Vec<(u16, u16)> {
        (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .filter(|&(x, y)| matches!(app.voice.controls.hit_at(x, y), Some(Hit::Pick(_))))
            .collect()
    }

    #[test]
    fn the_speed_picker_wraps_only_when_its_values_do_not_fit() {
        let t0 = Instant::now();
        // The five values take 28 columns in one row ("0.75x", "1x", "1.25x", "1.5x", "2x", each with a space either side):
        // 29 columns are one too few for them, 30 are exactly enough.
        for (width, rows) in [(29, 2), (30, 1)] {
            let mut app = drawn_app(t0, true, width, 30);
            app.voice.controls.open_picker();
            let mut term = Terminal::new(TestBackend::new(width, 30)).expect("test terminal");
            term.draw(|frame| app.draw(frame)).expect("draw");
            let lines: std::collections::BTreeSet<u16> =
                picker_cells(&app, width, 30).iter().map(|&(_, y)| y).collect();
            assert_eq!(lines.len(), rows, "the picker rows on a {width} column screen");
        }
    }

    #[test]
    fn the_speed_picker_sits_over_the_speed_button() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, true, 100, 30);
        app.voice.controls.open_picker();
        let mut term = Terminal::new(TestBackend::new(100, 30)).expect("test terminal");
        term.draw(|frame| app.draw(frame)).expect("draw");
        let button = app
            .voice
            .controls
            .hits()
            .iter()
            .find(|(_, hit)| *hit == Hit::Speed)
            .map(|(area, _)| *area);
        let button = button.expect("the speed button is on screen");
        let cells = picker_cells(&app, 100, 30);
        // One row of values above the button: its border row is the one right above the button, and its right edge
        // ends where the button ends.
        assert!(
            cells.iter().all(|&(_, y)| y == button.y - 2),
            "the values sit on the row above the button"
        );
        assert_eq!(
            cells.iter().map(|&(x, _)| x).max(),
            Some(button.right() - 2),
            "the picker ends at the button"
        );
    }

    #[test]
    fn a_value_wider_than_the_picker_starts_the_first_row_of_values() {
        let t0 = Instant::now();
        // Six columns leave four inside the box's edges, and one value takes seven: it is cut, and no row is left empty.
        let mut app = drawn_app(t0, true, 6, 30);
        app.voice.controls.open_picker();
        let mut term = Terminal::new(TestBackend::new(6, 30)).expect("test terminal");
        term.draw(|frame| app.draw(frame)).expect("draw");
        let cells = picker_cells(&app, 6, 30);
        let top = cells
            .iter()
            .map(|&(_, y)| y)
            .min()
            .expect("the picker shows on a 6 column screen");
        let (x, _) = cells[0];
        let above = term.backend().buffer()[(x, top - 1)].symbol().to_owned();
        assert_ne!(above, " ", "the row above the first values is the picker's border");
    }

    #[test]
    fn the_side_column_keeps_its_height_when_the_voice_panel_is_off() {
        let t0 = Instant::now();
        let mut app = App::new(Theme::default());
        app.toggle_side(t0);
        let mut term = Terminal::new(TestBackend::new(100, 30)).expect("test terminal");
        term.draw(|frame| app.draw(frame)).expect("draw");
        assert_eq!(
            app.side_area.bottom(),
            app.transcript_area.bottom(),
            "the column reaches the body's bottom row"
        );
    }

    #[test]
    fn nothing_covers_a_speed_of_the_open_picker() {
        let t0 = Instant::now();
        for (width, height) in [
            (200, 60),
            (100, 30),
            (60, 16),
            (40, 10),
            (30, 8),
            (22, 7),
            (80, 4),
            (80, 2),
        ] {
            let mut app = drawn_app(t0, true, width, height);
            every_speed_can_be_clicked(&mut app, width, height, "the strip alone");
            app.transcript.push_markdown(&"words under the picker ".repeat(200), t0);
            app.voice_event(SpeechEvent::OutputLost("the speakers".to_owned()), t0);
            every_speed_can_be_clicked(&mut app, width, height, "text and a notice");
            app.voice.hold.press_button(Rect::new(0, 0, 3, 1), t0);
            app.voice.hold.release_button(t0);
            assert!(app.voice.hold.shows());
            every_speed_can_be_clicked(&mut app, width, height, "under the hold sign");
        }
    }

    /// The first cell of `symbol` on `buf`, in the column `x` when one is given.
    fn cell_with(buf: &Buffer, symbol: &str, x: Option<u16>) -> (u16, u16) {
        buf.area
            .positions()
            .find(|at| x.is_none_or(|x| x == at.x) && buf[*at].symbol() == symbol)
            .map_or_else(|| panic!("{symbol} is on screen"), |at| (at.x, at.y))
    }

    /// The panel's box on a `width` by 30 screen leaves the scrollbar's column and the side column beside it. Which side
    /// column was drawn: none (0), the rail (1) or the open one (2); `None` where it took the screen over.
    fn box_beside_the_side_column(app: &mut App, width: u16) -> Option<usize> {
        let mut term = Terminal::new(TestBackend::new(width, 30)).expect("test terminal");
        for _ in 0..2 {
            term.draw(|frame| app.draw(frame)).expect("draw");
        }
        let (buf, side) = (term.backend().buffer(), app.side_area);
        let (right, top) = cell_with(buf, "╮", None);
        let bottom = cell_with(buf, "╯", Some(right)).1;
        if app.side.takes_over() {
            assert_eq!(right + 1, width, "{width} columns: no chat to stay beside");
            return None;
        }
        let chat_end = if side.width > 0 { side.x } else { width };
        let end = app.prompt_width(width).min(chat_end - 1);
        assert_eq!(right + 1, end, "{width} columns: one column is left for the scrollbar");
        assert!(
            (top..=bottom).all(|y| buf[(right + 1, y)].symbol() == " "),
            "{width} columns"
        );
        if side.width == 0 {
            return Some(0);
        }
        assert!(
            side.bottom() > bottom,
            "{width} columns: the side column goes on beside the panel"
        );
        Some(if app.side.shows_rail() { 1 } else { 2 })
    }

    #[test]
    fn the_side_column_and_the_scrollbar_column_stay_beside_the_voice_panel() {
        let t0 = Instant::now();
        let mut seen = [false; 3];
        // No column, the rail, the open column.
        let columns = [None, Some(true), Some(false)];
        for (width, column) in [40, 50, 60, 100, 160].into_iter().flat_map(|w| columns.map(|c| (w, c))) {
            let mut app = drawn_app(t0, true, width, 30);
            if let Some(collapsed) = column {
                assert!(app.side.select("git"));
                app.side.set_collapsed(collapsed);
            }
            app.transcript.push_markdown(&"a long chat\n\n".repeat(40), t0);
            if let Some(state) = box_beside_the_side_column(&mut app, width) {
                seen[state] = true;
            }
        }
        assert_eq!(
            seen, [true; 3],
            "no column, the rail and the open column were all drawn"
        );
    }

    /// A left press at `(x, y)`.
    fn press_at(x: u16, y: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// Opens a dialog: a report, which takes every key until it is closed.
    fn open_dialog(app: &mut App, now: Instant) {
        app.handle_ui(
            UiRequest::Report {
                title: "Notes".into(),
                lines: vec!["one".into()],
            },
            now,
        );
    }

    #[test]
    fn a_remote_provider_is_named_once_when_voice_turns_on() {
        // VM-98: the app's voice-on path asks the strip for the note; it is said once across off and on.
        let t0 = Instant::now();
        let mut app = App::new(Theme::default());
        app.footer.data.provider = Some("opencode".into());
        let note = remote_note_text("opencode");
        let mut seen = 0;
        for step in 0..3 {
            alt(&mut app, 'v', t0);
            if app.voice().live_line(t0).as_deref() == Some(note.as_str()) {
                seen += 1;
            }
            assert_eq!(app.voice().is_on(), step % 2 == 0, "the round toggle at step {step}");
        }
        assert_eq!(seen, 1, "the note is on the live line once: on, off, on");
    }

    /// The note was missing with `voice.startWithVoice`, and the helper's own note took its place a moment later.
    #[test]
    fn a_remote_provider_is_named_however_voice_starts_and_next_to_other_notes() {
        let t0 = Instant::now();
        let mut app = App::new(Theme::default());
        app.handle_ui(UiRequest::Voice(SpeechEvent::Power(true)), t0);
        assert_eq!(app.voice().live_line(t0), None, "the provider is not known yet");
        app.footer.data.provider = Some("opencode".into());
        app.handle_ui(UiRequest::Voice(SpeechEvent::Note("The mic closes.".into())), t0);
        let both = format!("{} The mic closes.", remote_note_text("opencode"));
        assert_eq!(app.voice().live_line(t0).as_deref(), Some(both.as_str()));
        assert_eq!(app.voice().said().as_deref(), Some(both.as_str()));
        let screen = screen_text(&mut app, 100, 30);
        assert!(
            screen.contains("Your words go to opencode") && screen.contains("The mic closes."),
            "{screen}"
        );
        app.voice_event(SpeechEvent::Heard("Hello.".into()), t0);
        assert_eq!(app.voice().live_line(t0).as_deref(), Some("Hello."));
        app.voice_event(SpeechEvent::Thinking, t0);
        assert_eq!(app.voice().live_line(t0), None, "said once");
    }

    #[test]
    fn the_speed_control_shows_the_speed_the_host_speaks_at() {
        let t0 = Instant::now();
        let mut app = App::new(Theme::default());
        app.voice_event(SpeechEvent::Power(true), t0);
        app.voice_event(SpeechEvent::Speed(Speed::spoken(115)), t0);
        let screen = screen_text(&mut app, 100, 30);
        assert!(screen.contains(" 1.15x "), "{screen}");
    }

    /// A reply may be read out for minutes (operator, 2026-12-28): one Esc ends that, and the next ones do what they did.
    #[test]
    fn esc_ends_the_reading_of_a_reply_and_nothing_else() {
        let t0 = Instant::now();
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let stop = Some(AppCommand::Voice(VoiceCommand::Stop));
        for (running, after) in [(true, Some(AppCommand::InterruptTools)), (false, None)] {
            let mut app = drawn_app(t0, true, 100, 30);
            app.running = running;
            for event in [
                SpeechEvent::NewAnswer,
                SpeechEvent::Produced("one two three".into()),
                SpeechEvent::Speaking,
            ] {
                app.voice_event(event, t0);
            }
            app.editor.set_text("a draft");
            assert_eq!(app.handle_key(esc, t0), stop, "with a draft in the prompt too");
            assert_eq!(app.editor.text(), "a draft");
            assert_eq!(app.voice().state(), VoiceState::Interrupted);
            app.editor.set_text("");
            assert_eq!(app.handle_key(esc, t0), after, "running: {running}");
        }
    }

    /// The Esc that leaves the side column is the column's: the reading ends with the next one.
    #[test]
    fn an_esc_that_gives_the_prompt_the_keys_back_leaves_the_reading_alone() {
        let t0 = Instant::now();
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let mut app = drawn_app(t0, true, 140, 30);
        for event in [
            SpeechEvent::NewAnswer,
            SpeechEvent::Produced("one two three".into()),
            SpeechEvent::Speaking,
        ] {
            app.voice_event(event, t0);
        }
        app.side.set_focused(true);
        assert_eq!(app.handle_key(esc, t0), None);
        assert_eq!(app.voice().state(), VoiceState::Speaking);
        assert_eq!(app.handle_key(esc, t0), Some(AppCommand::Voice(VoiceCommand::Stop)));
    }

    /// Enter picked a speed in a picker nobody saw, and the prompt was not sent.
    #[test]
    fn a_picker_goes_with_the_panel_when_the_helper_turns_voice_off() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, true, 100, 30);
        alt(&mut app, 's', t0);
        app.voice_event(SpeechEvent::Thinking, t0);
        assert!(app.voice_controls().picker_open(), "other events leave it open");
        app.voice_event(SpeechEvent::Power(false), t0);
        assert!(!app.voice_controls().picker_open());
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert!(!app.voice_key(enter, t0), "Enter is the prompt's");
    }

    /// The loop woke once a second for the clock and drew nothing.
    #[test]
    fn the_clock_and_the_word_being_said_are_drawn_when_they_move() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, true, 100, 30);
        let at = |ms| t0 + Duration::from_millis(ms);
        // Whether the tick at `now` asks for a frame; the frame is then drawn at `now`.
        let moved = |app: &mut App, now: Instant| {
            app.dirty = false;
            app.tick(now);
            let moved = app.needs_draw();
            app.draw_clock = Some(now);
            let _ = screen_text(app, 100, 30);
            moved
        };
        moved(&mut app, at(10));
        assert!(!moved(&mut app, at(900)), "the same second");
        assert!(moved(&mut app, at(1000)));
        assert!(!moved(&mut app, at(1100)));
        app.voice_event(SpeechEvent::NewAnswer, at(1100));
        app.voice_event(SpeechEvent::Produced("one two".into()), at(1100));
        app.voice_event(
            SpeechEvent::SentenceStart {
                words: 2,
                ms: 600,
                ends: Some(vec![300, 600]),
            },
            at(1100),
        );
        moved(&mut app, at(1100));
        assert!(!moved(&mut app, at(1300)));
        assert!(moved(&mut app, at(1400)), "the second word is being said");
        app.voice_event(SpeechEvent::Power(false), at(1500));
        moved(&mut app, at(1500));
        assert!(!moved(&mut app, at(9000)), "voice off");
    }

    #[test]
    fn a_local_provider_is_not_named_when_voice_turns_on() {
        let t0 = Instant::now();
        let mut app = App::new(Theme::default());
        app.footer.data.provider = Some("llama-swap".into());
        alt(&mut app, 'v', t0);
        assert!(app.voice().is_on());
        assert_eq!(app.voice().live_line(t0), None, "a local model is not named");
    }

    #[test]
    fn with_a_dialog_open_the_picker_keys_go_to_the_dialog() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, true, 100, 30);
        alt(&mut app, 's', t0);
        assert!(app.voice_controls().picker_open());
        open_dialog(&mut app, t0);
        for code in [
            KeyCode::Esc,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Enter,
        ] {
            let used = app.voice_key(KeyEvent::new(code, KeyModifiers::NONE), t0);
            assert!(!used, "{code:?} is the dialog's while a dialog is open");
        }
        assert!(app.voice_controls().picker_open(), "the picker keeps its state");
        assert_eq!(app.voice_controls().speed(), Speed::NORMAL, "no value was picked");
    }

    #[test]
    fn with_a_dialog_open_a_click_on_the_panel_is_not_the_panels() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, true, 100, 30);
        alt(&mut app, 's', t0);
        // The cells come from the frame drawn before the dialog: the picker's value and the mute control.
        let (pick_x, pick_y) = cell_of(&mut app, "1.5x");
        let (mute_x, mute_y) = cell_of(&mut app, "mute mic");
        open_dialog(&mut app, t0);
        assert!(
            !app.voice_mouse(press_at(pick_x, pick_y), t0),
            "a pick under a dialog is not taken"
        );
        assert_eq!(app.voice_controls().speed(), Speed::NORMAL);
        assert!(
            !app.voice_mouse(press_at(mute_x, mute_y), t0),
            "the mute control under a dialog is not taken"
        );
        assert!(!app.voice().muted());
    }

    #[test]
    fn with_a_model_overlay_open_a_click_on_the_round_button_is_not_the_panels() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, true, 100, 30);
        let (x, y) = cell_of(&mut app, "■");
        app.open_overlay(Overlay::Model(ModelPanel::new(&CommandData::default(), "")));
        assert!(!app.voice_mouse(press_at(x, y), t0));
        assert!(
            app.voice().is_on(),
            "the round button does not turn voice off under an overlay"
        );
    }

    #[test]
    fn the_voice_chords_wait_for_the_side_views_and_overlays() {
        // Each chord, with each box that has the keys: the chord is not used and the voice state does not change.
        let t0 = Instant::now();
        let states: [(&str, Set); 3] = [
            ("the side column has the keys", |app, _| app.side.set_focused(true)),
            ("the /model overlay is open", |app, _| {
                app.open_overlay(Overlay::Model(ModelPanel::new(&CommandData::default(), "")));
            }),
            ("a dialog is open", |app, now| open_dialog(app, now)),
        ];
        for (state, set) in states {
            for (id, _) in keys::CHORDS {
                let mut app = drawn_app(t0, true, 100, 30);
                set(&mut app, t0);
                let letter = id
                    .strip_prefix("alt+")
                    .and_then(|k| k.chars().next())
                    .expect("a letter chord");
                let state_before = (
                    app.voice().state(),
                    app.voice().muted(),
                    app.voice_controls().picker_open(),
                );
                let used = alt(&mut app, letter, t0);
                let state_after = (
                    app.voice().state(),
                    app.voice().muted(),
                    app.voice_controls().picker_open(),
                );
                assert!(!used && state_before == state_after, "{id} waits while {state}");
            }
        }
    }

    /// The host's text for a microphone that is not found: the notice that turns voice off.
    const NO_MIC: &str = "No microphone found: voice is off";

    /// The whole screen as text (one line per row), after a draw.
    fn screen_text(app: &mut App, width: u16, height: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
        term.draw(|frame| app.draw(frame)).expect("draw");
        let buf = term.backend().buffer().clone();
        (0..height)
            .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The call row's and the controls' words; none of them may be on screen with voice off.
    const VOICE_ROWS: [&str; 4] = ["Call", "Listening", "mute mic", "stop speaking"];

    #[test]
    fn a_helper_error_that_turns_voice_off_hides_the_panel_and_shows_the_notice() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, true, 100, 30);
        assert!(
            screen_text(&mut app, 100, 30).contains("mute mic"),
            "the panel shows with voice on"
        );
        // The host's order for a no_input error: voice off, then the notice.
        app.voice_event(SpeechEvent::Power(false), t0);
        app.voice_event(SpeechEvent::Notice(NO_MIC.into()), t0);
        let screen = screen_text(&mut app, 100, 30);
        assert!(screen.contains(NO_MIC), "the notice is on screen");
        for row in VOICE_ROWS {
            assert!(!screen.contains(row), "{row} is gone with voice off");
        }
        assert_eq!(app.voice_height(100, 30), 1, "the notice takes one line, not the panel");
        // The next key clears the notice: nothing of voice is left.
        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), t0);
        assert!(!app.voice().has_notice(), "the notice clears on the next key");
        assert_eq!(app.voice_height(100, 30), 0, "voice off with no notice: no rows");
    }

    #[test]
    fn alt_v_after_a_failed_start_asks_the_host_to_start_the_helper_again() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, true, 100, 30);
        app.voice_event(SpeechEvent::Power(false), t0);
        app.voice_event(SpeechEvent::Notice(NO_MIC.into()), t0);
        let command = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT), t0);
        assert_eq!(
            command,
            Some(AppCommand::Voice(VoiceCommand::On)),
            "off -> on starts the helper"
        );
        assert!(app.voice().is_on());
    }

    #[test]
    fn alt_v_on_then_off_removes_every_voice_row() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, false, 100, 30);
        let alt_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT);
        assert_eq!(app.handle_key(alt_v, t0), Some(AppCommand::Voice(VoiceCommand::On)));
        let on = screen_text(&mut app, 100, 30);
        assert!(on.contains("mute mic"), "the panel shows with voice on");
        assert_eq!(app.handle_key(alt_v, t0), Some(AppCommand::Voice(VoiceCommand::Off)));
        let off = screen_text(&mut app, 100, 30);
        for row in VOICE_ROWS {
            assert!(!off.contains(row), "{row} is gone after off");
        }
        assert_eq!(app.voice_height(100, 30), 0, "no panel rows with voice off");
        let glyphs = render::PanelGlyphs::of(app.glyph_tier);
        assert!(
            !off.contains(glyphs.round_on),
            "no round button on with voice off and no configuration"
        );
    }

    #[test]
    fn a_configured_voice_shows_the_mic_button_at_the_prompt_end_and_a_click_starts_it() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, false, 100, 30);
        app.handle_ui(UiRequest::VoiceConfigured(true), t0);
        let glyphs = render::PanelGlyphs::of(app.glyph_tier);
        let (x, y) = cell_of(&mut app, glyphs.round_off);
        assert!(x >= 90, "the mic is at the prompt line's right end, not at column {x}");
        assert_eq!(
            app.mouse(press_at(x, y), t0),
            Some(AppCommand::Voice(VoiceCommand::On)),
            "a click on the mic starts voice"
        );
    }

    /// A move of the pointer to `(x, y)` with no button down.
    fn moved_to(x: u16, y: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Moved,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// A left release at `(x, y)`.
    fn release_at(x: u16, y: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// The colour the cell `(x, y)` is filled with in a fresh draw of the 100 by 30 screen: its background, or its
    /// foreground where the cell is reversed (a `filled` style).
    fn bg_at(app: &mut App, (x, y): (u16, u16)) -> Color {
        let mut term = Terminal::new(TestBackend::new(100, 30)).expect("test terminal");
        term.draw(|frame| app.draw(frame)).expect("draw");
        let cell = &term.backend().buffer()[(x, y)];
        if cell.modifier.contains(Modifier::REVERSED) {
            cell.fg
        } else {
            cell.bg
        }
    }

    #[test]
    fn a_pointer_over_a_button_fills_it_until_it_leaves() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, true, 100, 30);
        let theme = Theme::default();
        let cell = cell_of(&mut app, "mute mic");
        assert_eq!(
            bg_at(&mut app, cell),
            theme.color(Token::SelectedBg),
            "at rest: the dim fill"
        );
        assert!(!app.needs_draw(), "the frame is drawn");
        app.voice_mouse(moved_to(cell.0, cell.1), t0);
        assert_eq!(app.voice_controls().hover(), Some(Hit::Mute));
        assert!(app.needs_draw(), "a pointer over a button asks for a frame");
        assert_eq!(
            bg_at(&mut app, cell),
            theme.color(Token::Accent),
            "under the pointer: Accent"
        );
        app.voice_mouse(moved_to(0, 0), t0);
        assert_eq!(app.voice_controls().hover(), None, "off the buttons nothing is hovered");
        assert_eq!(
            bg_at(&mut app, cell),
            theme.color(Token::SelectedBg),
            "and the fill goes"
        );
    }

    #[test]
    fn a_press_holds_the_button_down_until_the_release() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, true, 100, 30);
        let theme = Theme::default();
        let cell = cell_of(&mut app, "1x");
        app.voice_mouse(moved_to(cell.0, cell.1), t0);
        assert_eq!(bg_at(&mut app, cell), theme.color(Token::Accent), "hovered: Accent");
        app.voice_mouse(press_at(cell.0, cell.1), t0);
        assert_eq!(app.voice_controls().pressed(), Some(Hit::Speed));
        assert_eq!(bg_at(&mut app, cell), theme.color(Token::Text), "held down: Text");
        app.voice_mouse(release_at(cell.0, cell.1), t0);
        assert_eq!(app.voice_controls().pressed(), None, "the release lets the button up");
        assert_eq!(
            bg_at(&mut app, cell),
            theme.color(Token::Accent),
            "the picker is open: the speed button stays Accent"
        );
    }

    #[test]
    fn the_speed_button_is_filled_while_the_picker_is_open_from_the_keys() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, true, 100, 30);
        let theme = Theme::default();
        let cell = cell_of(&mut app, "1x");
        assert_eq!(
            bg_at(&mut app, cell),
            theme.color(Token::SelectedBg),
            "at rest: the dim fill"
        );
        alt(&mut app, 's', t0);
        assert_eq!(
            bg_at(&mut app, cell),
            theme.color(Token::Accent),
            "the open picker: Accent"
        );
    }

    #[test]
    fn the_mute_and_the_stop_controls_show_their_state_and_when_they_work() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, true, 100, 30);
        let theme = Theme::default();
        let mute = cell_of(&mut app, "mute mic");
        let speed = cell_of(&mut app, "1x");
        let stop = cell_of(&mut app, "stop speaking");
        assert_eq!(
            bg_at(&mut app, mute),
            theme.color(Token::SelectedBg),
            "mute works at rest"
        );
        assert_ne!(
            bg_at(&mut app, stop),
            theme.color(Token::SelectedBg),
            "stop is dimmed while nothing is said"
        );
        app.voice_event(SpeechEvent::Speaking, t0);
        let stop = cell_of(&mut app, "stop speaking");
        assert_eq!(
            bg_at(&mut app, stop),
            theme.color(Token::SelectedBg),
            "stop works while speech goes on"
        );
        alt(&mut app, 'u', t0);
        let mute = cell_of(&mut app, "unmute mic");
        assert_eq!(
            bg_at(&mut app, mute),
            theme.color(Token::Error),
            "muted: the mute button is Error"
        );
        assert_eq!(
            bg_at(&mut app, speed),
            theme.color(Token::SelectedBg),
            "muting fills nothing else"
        );
        assert_eq!(
            bg_at(&mut app, stop),
            theme.color(Token::SelectedBg),
            "and not the stop one"
        );
    }

    #[test]
    fn a_dialog_over_a_hovered_button_asks_for_a_frame_when_the_hover_goes() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, true, 100, 30);
        let cell = cell_of(&mut app, "mute mic");
        app.voice_mouse(moved_to(cell.0, cell.1), t0);
        let _ = bg_at(&mut app, cell);
        open_dialog(&mut app, t0);
        let _ = bg_at(&mut app, cell);
        assert!(!app.needs_draw(), "the frame with the dialog is drawn");
        app.voice_mouse(moved_to(cell.0, cell.1), t0);
        assert_eq!(
            app.voice_controls().hover(),
            None,
            "a dialog takes the pointer: nothing is hovered"
        );
        assert!(app.needs_draw(), "the hover went: a frame is asked for");
    }

    #[test]
    fn the_mouse_moves_are_reported_while_voice_is_on() {
        let t0 = Instant::now();
        let mut app = drawn_app(t0, false, 100, 30);
        assert_eq!(
            app.voice_mouse_modes(false),
            b"",
            "voice off and never on: nothing to write"
        );
        assert!(alt(&mut app, 'v', t0));
        assert_eq!(
            app.voice_mouse_modes(false),
            b"\x1b[?1003h",
            "voice on: every move is reported"
        );
        assert_eq!(app.voice_mouse_modes(false), b"", "reported once, not again each frame");
        assert_eq!(
            app.voice_mouse_modes(true),
            b"\x1b[?1003h",
            "a frame that turned the moves off turns them on again"
        );
        assert!(alt(&mut app, 'v', t0));
        assert_eq!(
            app.voice_mouse_modes(false),
            b"\x1b[?1003l\x1b[?1002h",
            "voice off: the moves go off and the drags stay"
        );
        assert_eq!(app.voice_mouse_modes(false), b"", "off: nothing more to write");
    }
}
