//! The first screen: the welcome the boot animation climbs into, and the UI's own first frame. The app's empty transcript
//! shows [`welcome`] until the conversation starts (a prompt sent, a session resumed): typing in the prompt does not hide
//! it. The boot's base is the same draw, so the last boot frame is the first UI frame cell by cell.
//!
//! The welcome's spider is the welcome scene of `spider.ts` at [`SPIDER_T_MS`], computed once: it is still (no tap, no
//! glint), so the welcome does not change between the last boot frame and the first UI frame. Its idle animation is an
//! open item (see the boot's docs).

use std::cell::RefCell;
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::glyph::{self, GlyphTier};
use super::model;
use super::scene;
use super::welcome;
use super::welcome_data::{Activity, Recent, WelcomeData, WelcomeInfo};

/// The Resume list of the session reads is shown this long after the first UI tick, unless the user types first
/// (see [`FirstFrame::set_recent`]).
pub const RECENT_DELAY: Duration = Duration::from_secs(1);

/// The time the welcome's spider is drawn at, in ms of the welcome scene. 3000 is after the drop (1200 ms), with the web
/// spread, and between the glints and the taps of the idle loop.
pub const SPIDER_T_MS: f64 = 3000.0;

/// What the first screen shows: the welcome data and whether the user has typed or pasted anything yet.
pub struct FirstFrame {
    data: WelcomeData,
    typed: bool,
    /// Session reads that finished but are not shown yet.
    pending: Option<Recent>,
    /// When `pending` shows without a key: set at the first tick after it arrived.
    due: Option<Instant>,
    /// The terminal environment the spider's glyph set and colour depth come from (see [`FirstFrame::set_env`]).
    env: fn(&str) -> Option<String>,
    /// The glyph tier of the spider (see [`FirstFrame::set_glyphs`]).
    glyphs: GlyphTier,
    /// The theme is a light one (see [`FirstFrame::set_light`]).
    light: bool,
    /// The spider as it was last drawn, with the tier it was drawn in (see [`FirstFrame::draw_spider`]).
    art: RefCell<Option<(GlyphTier, Buffer)>>,
}

impl FirstFrame {
    /// The first screen with `data` (use [`welcome_data::placeholder`](super::welcome_data::placeholder) until the session reads have finished).
    pub fn new(data: WelcomeData) -> Self {
        Self {
            data,
            typed: false,
            pending: None,
            due: None,
            env: process_env,
            glyphs: GlyphTier::Nerd,
            light: false,
            art: RefCell::default(),
        }
    }

    /// The session reads have finished. The boot's frames and the first UI frame keep the placeholder: the list shows
    /// after the first key or paste, or [`RECENT_DELAY`] after the first UI tick (see [`FirstFrame::tick`]).
    pub fn set_recent(&mut self, recent: Recent) {
        if self.typed {
            self.data.set_recent(recent);
        } else {
            self.pending = Some(recent);
        }
    }

    /// The id of the session in Resume row `slot` (0 is the newest), while the list is shown.
    pub fn session_id(&self, slot: usize) -> Option<&str> {
        self.data.sessions.as_deref()?.get(slot).map(|s| s.id.as_str())
    }

    /// Shows a pending Resume list once its delay has passed; starts the delay at the first call after it arrived.
    /// True when the list was shown now.
    pub fn tick(&mut self, now: Instant) -> bool {
        if self.pending.is_none() {
            return false;
        }
        let due = *self.due.get_or_insert(now + RECENT_DELAY);
        if now < due {
            return false;
        }
        self.show_pending();
        true
    }

    /// When a pending Resume list is due; `None` when nothing waits for a time.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.pending.as_ref().and(self.due)
    }

    fn show_pending(&mut self) {
        if let Some(recent) = self.pending.take() {
            self.data.set_recent(recent);
        }
        self.due = None;
    }

    /// The startup facts of the header (the version and the model), once the caller knows them.
    pub fn set_info(&mut self, info: WelcomeInfo) {
        self.data.info = info;
    }

    /// Picks the spider's glyph set and colour depth from `env` instead of this process's environment (the default,
    /// see [`process_env`]). A caller that knows the terminal, or a test that pins it, decides here, so the same screen
    /// is drawn on every OS.
    pub fn set_env(&mut self, env: fn(&str) -> Option<String>) {
        self.env = env;
        self.art = RefCell::default();
    }

    /// The glyph tier the spider and the welcome's marks are drawn with: the TUI's icon mode, resolved at startup (see
    /// [`GlyphTier`]). The default is the terminal's own sextant or quadrant set.
    pub fn set_glyphs(&mut self, tier: GlyphTier) {
        self.glyphs = tier;
    }

    /// Whether the theme is a light one: the steps of the activity graph are then the other way round.
    pub fn set_light(&mut self, light: bool) {
        self.light = light;
    }

    /// [`Self::set_light`], for a new one.
    #[must_use]
    pub fn with_light(mut self, light: bool) -> Self {
        self.light = light;
        self
    }

    /// The days were counted anew: the graph shows it now, or with the reads that still wait.
    pub fn set_activity(&mut self, activity: Activity) {
        match &mut self.pending {
            Some(recent) => recent.activity = Some(activity),
            None => self.data.set_activity(activity),
        }
    }

    /// The user has pressed a key or pasted: a Resume list still waiting shows now. The welcome itself stays until the
    /// transcript has something (the prompt sent, a session resumed), so a prompt being typed does not hide it.
    pub fn input_seen(&mut self) {
        self.typed = true;
        self.show_pending();
    }

    /// Draws the welcome into `area` while the transcript is empty. Otherwise draws nothing.
    pub fn draw_if_empty(&self, buf: &mut Buffer, area: Rect, transcript_empty: bool) {
        if !transcript_empty {
            return;
        }
        let paint = welcome::Paint {
            depth: glyph::colour_depth(&self.env),
            light: self.light,
        };
        welcome::render_with(buf, area, &self.data, self.glyphs, paint, &|buf, area| {
            self.draw_spider(buf, area);
        });
    }

    /// Paints the spider into `area`. It does not move, and computing it takes most of a frame: it is computed once for a
    /// size and a glyph tier, and copied into every other frame of the welcome (each key typed under it is one).
    fn draw_spider(&self, buf: &mut Buffer, area: Rect) {
        if glyph::tier_glyph(self.glyphs, &self.env).is_none() {
            return;
        }
        let own = Rect::new(0, 0, area.width, area.height);
        let mut art = self.art.borrow_mut();
        let kept = art
            .take()
            .filter(|(tier, kept)| *tier == self.glyphs && kept.area == own);
        let (_, kept) = art.insert(kept.unwrap_or_else(|| {
            let mut fresh = Buffer::empty(own);
            spider(&mut fresh, own, self.env, self.glyphs);
            (self.glyphs, fresh)
        }));
        for at in own.positions() {
            let from = &kept[at];
            if let Some(cell) = buf.cell_mut((area.x + at.x, area.y + at.y)) {
                cell.set_symbol(from.symbol()).set_fg(from.fg).set_bg(from.bg);
            }
        }
    }
}

/// Paints the welcome scene (34 by 15 cells at most) into the rectangle the welcome gives, in the glyph tier `tier` and the
/// colour depth `env` names.
fn spider(buf: &mut Buffer, area: Rect, env: fn(&str) -> Option<String>, tier: GlyphTier) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let sample = model::intro_sampler(SPIDER_T_MS);
    let all_row = |_: u16| Some((0, area.width));
    scene::paint_cells(
        buf,
        (area.x, area.y),
        (area.width, area.height),
        &sample,
        &all_row,
        tier,
        &env,
    );
}

/// A variable of this process's environment: the terminal the welcome draws for unless the caller pins one.
fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::welcome_data::{Recent, WelcomeSession, WelcomeUsage, placeholder};

    fn recent() -> Recent {
        Recent {
            sessions: vec![WelcomeSession {
                id: "sess-newest".into(),
                title: "Newest".into(),
                named: false,
                model: None,
                mtime_ms: 1,
            }],
            activity: None,
            extensions: 0,
            context_files: 0,
            usage: WelcomeUsage {
                fetched_at_ms: None,
                providers: Vec::new(),
            },
        }
    }

    /// The welcome of a truecolour terminal, in the tier `tier`.
    fn welcome_in(tier: GlyphTier) -> FirstFrame {
        let mut frame = FirstFrame::new(placeholder());
        frame.set_env(|name| (name == "COLORTERM").then(|| "truecolor".to_owned()));
        frame.set_glyphs(tier);
        frame
    }

    fn drawn(frame: &FirstFrame, area: Rect) -> Buffer {
        let mut buf = Buffer::empty(area);
        frame.draw_if_empty(&mut buf, area, true);
        buf
    }

    /// The kept spider is the one a fresh frame draws, for each size and tier, and a second frame does not compute it again.
    #[test]
    fn the_spider_is_computed_once_for_a_size_and_a_tier() {
        let mut frame = welcome_in(GlyphTier::Nerd);
        let kept = |frame: &FirstFrame| frame.art.borrow().as_ref().map(|(_, buf)| buf.content.as_ptr());
        let tiers = [GlyphTier::Nerd, GlyphTier::Unicode, GlyphTier::Ascii];
        let sizes = [Rect::new(0, 0, 120, 40), Rect::new(0, 0, 60, 20)];
        for (tier, area) in tiers.into_iter().flat_map(|tier| sizes.map(|area| (tier, area))) {
            frame.set_glyphs(tier);
            let first = drawn(&frame, area);
            assert!(first == drawn(&welcome_in(tier), area), "{tier:?} at {area}");
            let before = kept(&frame);
            assert!(
                tier != GlyphTier::Nerd || before.is_some(),
                "the spider is kept at {area}"
            );
            assert!(first == drawn(&frame, area), "{tier:?} at {area}, again");
            assert_eq!(kept(&frame), before, "the second frame copies the first one's spider");
        }
    }

    #[test]
    fn a_pending_resume_list_shows_after_its_delay_and_not_before() {
        let mut frame = FirstFrame::new(placeholder());
        frame.set_recent(recent());
        assert_eq!(
            frame.session_id(0),
            None,
            "the placeholder is shown while the list waits"
        );
        let start = Instant::now();
        assert_eq!(
            frame.next_deadline(),
            None,
            "no deadline before the first tick starts the delay"
        );
        assert!(!frame.tick(start));
        assert_eq!(frame.next_deadline(), Some(start + RECENT_DELAY));
        assert!(!frame.tick(start + RECENT_DELAY / 2));
        assert_eq!(frame.session_id(0), None);
        assert!(frame.tick(start + RECENT_DELAY), "the list shows at its deadline");
        assert_eq!(frame.session_id(0), Some("sess-newest"));
        assert_eq!(frame.session_id(1), None);
        assert_eq!(frame.next_deadline(), None);
    }

    #[test]
    fn a_key_press_shows_the_pending_list_at_once_and_later_lists_at_once() {
        let mut frame = FirstFrame::new(placeholder());
        frame.set_recent(recent());
        frame.input_seen();
        assert_eq!(frame.session_id(0), Some("sess-newest"));
        let mut later = FirstFrame::new(placeholder());
        later.input_seen();
        later.set_recent(recent());
        assert_eq!(later.session_id(0), Some("sess-newest"));
    }

    #[test]
    fn the_startup_facts_and_the_environment_are_the_ones_set() {
        let mut frame = FirstFrame::new(placeholder());
        let info = WelcomeInfo {
            version: "9.9.9".into(),
            model: Some("m".into()),
            extensions: 3,
            context_files: 4,
        };
        frame.set_info(info.clone());
        assert_eq!(frame.data.info, info);
        frame.set_env(|name| (name == "PROBE").then(|| "value".to_owned()));
        assert_eq!((frame.env)("PROBE").as_deref(), Some("value"));
        assert_eq!((frame.env)("OTHER"), None);
    }

    #[test]
    fn the_process_environment_is_read_for_real() {
        let name = "PATH";
        assert_eq!(process_env(name), std::env::var(name).ok());
        assert!(process_env(name).is_some_and(|v| !v.is_empty()));
    }

    #[test]
    fn the_welcome_is_drawn_only_while_the_transcript_is_empty() {
        let frame = FirstFrame::new(placeholder());
        let area = Rect::new(0, 0, 40, 20);
        let mut drawn = Buffer::empty(area);
        frame.draw_if_empty(&mut drawn, area, true);
        assert_ne!(drawn, Buffer::empty(area), "an empty transcript shows the welcome");
        let mut hidden = Buffer::empty(area);
        frame.draw_if_empty(&mut hidden, area, false);
        assert_eq!(
            hidden,
            Buffer::empty(area),
            "a transcript with content shows no welcome"
        );
    }
    #[test]
    fn set_light_repaints_the_graph_in_the_light_steps_and_set_activity_keeps_the_counts() {
        use crate::welcome_data::{Activity, DayUse};
        let activity = Activity {
            first_day: 20_000,
            today: 20_000,
            days: vec![DayUse {
                answers: 3,
                sessions: 1,
                runs: 0,
                cost_usd: 0.0,
            }],
            counting: false,
        };
        let mut data = placeholder();
        data.activity = Some(activity.clone());
        data.now_ms = 1_800_000_000_000;
        let area = Rect::new(0, 0, 120, 40);
        let mut frame = welcome_in(GlyphTier::Nerd);
        frame.data = data;
        let dark = drawn(&frame, area);
        frame.set_light(true);
        let light = drawn(&frame, area);
        assert_ne!(dark, light, "the graph cells take the light steps");
        let mut frame = FirstFrame::new(placeholder());
        frame.set_activity(activity.clone());
        assert_eq!(frame.data.activity, Some(activity.clone()));
        let mut pending = FirstFrame::new(placeholder());
        pending.set_recent(recent());
        pending.set_activity(activity.clone());
        pending.input_seen();
        assert_eq!(
            pending.data.activity,
            Some(activity),
            "the activity went with the pending reads"
        );
    }
}
