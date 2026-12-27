//! The scheduler the app loop drives: no threads, no timers. The app asks [`Ticker::next_deadline`] how long it
//! may sleep (`None` = nothing moves, sleep until input) and calls [`Ticker::tick`] when the time has come.

use std::any::Any;
use std::time::{Duration, Instant};

use crate::frame::Frame;
use crate::widget::{Animation, FRAME_CAP, FRAME_SLACK};

/// Identifies an animation held by a [`Ticker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AnimId(u64);

/// Lets the ticker hand an animation back as its concrete type.
trait Slot: Animation {
    fn any_mut(&mut self) -> &mut dyn Any;
}

impl<T: Animation + 'static> Slot for T {
    fn any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

struct Entry {
    id: AnimId,
    anim: Box<dyn Slot>,
    last: Option<Instant>,
    due: Instant,
    frame: Frame,
}

/// Holds the active animations and advances them, at most [`FRAME_CAP`] apart.
///
/// Frames sit on a grid: each animation is next due one interval after its previous due time (not after the late
/// moment it actually ran), and a frame may come [`FRAME_SLACK`] early, so timer rounding does not slow it down.
/// After a stall it skips the missed frames instead of catching up in a burst.
#[derive(Default)]
pub struct Ticker {
    entries: Vec<Entry>,
    next_id: u64,
    /// Grid slot of the last frame.
    last_frame: Option<Instant>,
}

impl Ticker {
    /// An idle ticker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Start `anim` in a `width` x `height` area; its first frame is due at `now`.
    pub fn add<A: Animation + 'static>(&mut self, mut anim: A, width: usize, height: usize, now: Instant) -> AnimId {
        anim.init(Frame::with_capacity(width, height));
        let id = AnimId(self.next_id);
        self.next_id += 1;
        let frame = Frame::with_capacity(width, height);
        self.entries.push(Entry {
            id,
            anim: Box::new(anim),
            last: None,
            due: now,
            frame,
        });
        id
    }

    /// Stop an animation. Returns `false` when it was not running (finished or removed).
    pub fn remove(&mut self, id: AnimId) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != id);
        self.entries.len() != before
    }

    /// The animation as its concrete type (to change its message, resize it, ...), or `None` when it has finished,
    /// was removed, or is another type.
    pub fn get_mut<A: Animation + 'static>(&mut self, id: AnimId) -> Option<&mut A> {
        self.entry_mut(id)?.anim.any_mut().downcast_mut()
    }

    /// Resize an animation; it redraws on the next tick.
    pub fn resize(&mut self, id: AnimId, width: usize, height: usize, now: Instant) {
        if let Some(e) = self.entry_mut(id) {
            e.anim.resize(width, height);
            e.frame.resize(width, height);
            e.due = e.due.min(now);
        }
    }

    /// The latest frame of an animation (blank before its first tick).
    pub fn frame(&self, id: AnimId) -> Option<&Frame> {
        self.entries.iter().find(|e| e.id == id).map(|e| &e.frame)
    }

    /// `true` when nothing animates.
    pub fn is_idle(&self) -> bool {
        self.entries.is_empty()
    }

    /// When the next frame is due (not before `now`, never earlier than [`FRAME_CAP`] minus [`FRAME_SLACK`] after
    /// the last frame); `None` when idle, so the app can sleep until input arrives.
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let due = self.entries.iter().map(|e| e.due).min()?.max(now);
        Some(
            self.last_frame
                .map_or(due, |last| due.max(last + FRAME_CAP.saturating_sub(FRAME_SLACK))),
        )
    }

    /// Advance every animation that is due at `now` (or within [`FRAME_SLACK`]) and drop the finished ones.
    /// Returns `true` when a frame changed (the app should redraw). A finished animation is dropped right after its
    /// last update. Calls earlier than the next slot of the [`FRAME_CAP`] grid (less the slack) do nothing.
    pub fn tick(&mut self, now: Instant) -> bool {
        let soon = now + FRAME_SLACK;
        if self.last_frame.is_some_and(|last| soon < last + FRAME_CAP) {
            return false;
        }
        let mut changed = false;
        for e in self.entries.iter_mut().filter(|e| e.due <= soon) {
            let dt = e
                .last
                .map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
            e.frame = e.anim.update(dt);
            e.last = Some(now);
            let step = e.anim.frame_interval().max(FRAME_CAP);
            e.due = Some(e.due + step).filter(|&due| due > now).unwrap_or(now + step);
            changed = true;
        }
        if changed {
            // The slot after the last one; after a stall of a frame or more the grid restarts at `now`.
            let slot = self.last_frame.map(|last| last + FRAME_CAP);
            self.last_frame = Some(slot.filter(|&s| s + FRAME_CAP > now).unwrap_or(now));
        }
        self.entries.retain(|e| !e.anim.is_done());
        changed
    }

    fn entry_mut(&mut self, id: AnimId) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SPINNER_INTERVAL, Spinner};
    use ratatui::style::Style;

    /// Finishes after `left` updates; records the dts it got.
    struct Countdown {
        left: u32,
        dts: Vec<Duration>,
    }
    impl Animation for Countdown {
        fn update(&mut self, dt: Duration) -> Frame {
            self.left = self.left.saturating_sub(1);
            self.dts.push(dt);
            Frame::with_capacity(1, 1)
        }
        fn is_done(&self) -> bool {
            self.left == 0
        }
        fn resize(&mut self, _w: usize, _h: usize) {}
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn idle_ticker_has_no_deadline() {
        let mut t = Ticker::new();
        let now = Instant::now();
        assert!(t.is_idle());
        assert_eq!(t.next_deadline(now), None);
        assert!(!t.tick(now));
    }

    #[test]
    fn spinner_deadlines_follow_its_interval() {
        let t0 = Instant::now();
        let mut t = Ticker::new();
        let id = t.add(Spinner::new(SPINNER_INTERVAL, Style::new()), 1, 1, t0);
        assert_eq!(t.next_deadline(t0), Some(t0));
        assert_eq!(
            t.next_deadline(t0 + ms(5)),
            Some(t0 + ms(5)),
            "overdue frames are due now"
        );
        assert!(t.tick(t0));
        assert_eq!(t.frame(id).unwrap().get_cell(0, 0).unwrap().ch().to_string(), "⠋");
        assert_eq!(t.next_deadline(t0), Some(t0 + SPINNER_INTERVAL));
        assert!(!t.tick(t0 + ms(40)), "not due yet");
        assert!(t.tick(t0 + SPINNER_INTERVAL));
        assert_eq!(t.frame(id).unwrap().get_cell(0, 0).unwrap().ch().to_string(), "⠙");
    }

    #[test]
    fn frame_cap_limits_to_60_fps() {
        let t0 = Instant::now();
        let mut t = Ticker::new();
        t.add(Countdown { left: 100, dts: vec![] }, 1, 1, t0);
        assert!(t.tick(t0));
        assert_eq!(t.next_deadline(t0), Some(t0 + FRAME_CAP));
        t.add(Countdown { left: 100, dts: vec![] }, 1, 1, t0 + ms(1));
        assert_eq!(
            t.next_deadline(t0 + ms(1)),
            Some(t0 + FRAME_CAP.saturating_sub(FRAME_SLACK)),
            "a new animation waits for the cap too"
        );
        assert!(!t.tick(t0 + ms(10)));
        let mut frames = 0;
        for i in 0..10_000 {
            frames += u32::from(t.tick(t0 + Duration::from_micros(100 * i)));
        }
        assert!((59..=61).contains(&frames), "{frames} frames in one second");
    }

    /// Wakes `late` after each deadline (timer rounding, scheduling) for one second; returns the frames.
    fn frames_in_one_second(t: &mut Ticker, t0: Instant, late: impl Fn(u32) -> Duration) -> u32 {
        let (mut now, mut frames) = (t0, 0);
        for i in 0.. {
            now = t.next_deadline(now).unwrap() + late(i);
            if now >= t0 + ms(1000) {
                return frames;
            }
            frames += u32::from(t.tick(now));
        }
        unreachable!()
    }

    #[test]
    fn late_wakeups_keep_60_fps() {
        let t0 = Instant::now();
        let mut t = Ticker::new();
        t.add(
            Countdown {
                left: 1000,
                dts: vec![],
            },
            1,
            1,
            t0,
        );
        // Up to 1.5 ms late: relative scheduling would drift to about 57 frames.
        let frames = frames_in_one_second(&mut t, t0, |i| Duration::from_micros(u64::from(i % 4) * 500));
        assert!((60..=61).contains(&frames), "{frames} frames in one second");
    }

    #[test]
    fn a_stall_skips_frames_instead_of_bursting() {
        let t0 = Instant::now();
        let mut t = Ticker::new();
        let id = t.add(
            Countdown {
                left: 1000,
                dts: vec![],
            },
            1,
            1,
            t0,
        );
        assert!(t.tick(t0));
        let late = t0 + ms(100);
        assert!(t.tick(late));
        assert!(!t.tick(late + ms(1)), "no catch-up frames");
        let next = t.next_deadline(late).unwrap();
        assert_eq!(next, late + FRAME_CAP, "the grid restarts after the stall");
        assert!(t.tick(next));
        assert_eq!(
            t.get_mut::<Countdown>(id).unwrap().dts,
            [Duration::ZERO, ms(100), FRAME_CAP]
        );
        let early = next + FRAME_CAP.saturating_sub(FRAME_SLACK);
        assert_eq!(t.next_deadline(next), Some(next + FRAME_CAP));
        assert!(t.tick(early), "a frame may come FRAME_SLACK early");
    }

    #[test]
    fn finished_animations_are_dropped_and_dt_is_passed() {
        let t0 = Instant::now();
        let mut t = Ticker::new();
        let id = t.add(Countdown { left: 3, dts: vec![] }, 1, 1, t0);
        assert!(t.tick(t0));
        assert!(t.tick(t0 + ms(20)));
        assert_eq!(t.get_mut::<Countdown>(id).unwrap().dts, [Duration::ZERO, ms(20)]);
        assert!(t.get_mut::<Spinner>(id).is_none(), "wrong type");
        assert!(t.tick(t0 + ms(50)));
        assert!(t.is_idle());
        assert_eq!(t.next_deadline(t0 + ms(50)), None);
        assert!(t.frame(id).is_none());
        assert!(!t.remove(id));
    }

    #[test]
    fn remove_and_resize() {
        let t0 = Instant::now();
        let mut t = Ticker::new();
        let a = t.add(Spinner::new(SPINNER_INTERVAL, Style::new()), 1, 1, t0);
        let b = t.add(Spinner::new(SPINNER_INTERVAL, Style::new()), 1, 1, t0);
        assert_ne!(a, b);
        t.tick(t0);
        t.resize(a, 3, 2, t0 + ms(20));
        assert_eq!(t.frame(a).unwrap().dims(), Some((2, 3)));
        assert_eq!(
            t.next_deadline(t0 + ms(20)),
            Some(t0 + ms(20)),
            "a resized animation redraws now"
        );
        t.resize(AnimId(99), 1, 1, t0);
        assert!(t.remove(a));
        assert!(!t.remove(a));
        assert!(!t.is_idle());
    }
}
