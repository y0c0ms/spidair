//! The strip's controls: the round on/off button (VM-48), the turn line's three controls (VM-92, VM-93), the speed button
//! and its picker (VM-94), and the hit areas a mouse click is matched against.

use ratatui::layout::Rect;

use super::Speed;

/// What a click on the strip's controls means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// The round button at the prompt line's right end: voice on or off.
    Round,
    /// The microphone by the prompt: hold to speak.
    Hold,
    /// "Mute mic" in the call row.
    Mute,
    /// "Stop speaking" in the call row.
    Stop,
    /// The speed button ("1x"): opens the picker.
    Speed,
    /// One value in the open picker.
    Pick(Speed),
}

/// Where a speed value is set. Persisting it to `voice.speed` is the settings' job (P9), not the strip's.
pub trait SpeedSetter {
    /// The speed the next sentence is spoken at.
    fn set_speed(&mut self, speed: Speed);
}

/// The strip's control state: the speed, whether the picker is open and which value its keys highlight, and the
/// rectangles drawn last frame.
#[derive(Debug, Clone)]
pub struct Controls {
    /// The speed the next sentence is spoken at.
    speed: Speed,
    /// The picker is open.
    picker: bool,
    /// The picker's highlighted value (an index into [`Speed::PICKER`]).
    highlight: usize,
    /// The control under the pointer, and the one the button is held down on.
    hover: Option<Hit>,
    pressed: Option<Hit>,
    /// The hit areas of the last frame, in drawing order (the last one wins).
    hits: Vec<(Rect, Hit)>,
}

impl Default for Controls {
    fn default() -> Self {
        Self::new()
    }
}

impl Controls {
    /// The controls at 1x with the picker closed.
    #[must_use]
    pub fn new() -> Self {
        Self {
            speed: Speed::NORMAL,
            picker: false,
            highlight: index_of(Speed::NORMAL),
            hover: None,
            pressed: None,
            hits: Vec::new(),
        }
    }

    /// The control under the pointer.
    #[must_use]
    pub fn hover(&self) -> Option<Hit> {
        self.hover
    }

    /// The control the mouse button is held down on.
    #[must_use]
    pub fn pressed(&self) -> Option<Hit> {
        self.pressed
    }

    /// The pointer is over `hover`, with the button held down on `pressed`; `true` when that looks different.
    pub fn point(&mut self, hover: Option<Hit>, pressed: Option<Hit>) -> bool {
        let changed = (self.hover, self.pressed) != (hover, pressed);
        (self.hover, self.pressed) = (hover, pressed);
        changed
    }

    /// The current speed.
    #[must_use]
    pub fn speed(&self) -> Speed {
        self.speed
    }

    /// The speed the host speaks at, which nobody picked here: the setting's.
    pub fn show_speed(&mut self, speed: Speed) {
        self.speed = speed;
    }

    /// Whether the picker is open.
    #[must_use]
    pub fn picker_open(&self) -> bool {
        self.picker
    }

    /// The value the picker's keys highlight.
    #[must_use]
    pub fn highlight(&self) -> Speed {
        Speed::PICKER[self.highlight]
    }

    /// Opens the picker, with the current speed highlighted.
    pub fn open_picker(&mut self) {
        self.picker = true;
        self.highlight = index_of(self.speed);
    }

    /// Opens the picker when it is closed, closes it when it is open (Alt+S).
    pub fn toggle_picker(&mut self) {
        if self.picker {
            self.close_picker();
        } else {
            self.open_picker();
        }
    }

    /// Closes the picker without a pick (Esc).
    pub fn close_picker(&mut self) {
        self.picker = false;
    }

    /// Moves the highlight by `delta` values, stopping at the ends.
    pub fn move_highlight(&mut self, delta: isize) {
        let last = Speed::PICKER.len() - 1;
        self.highlight = self.highlight.saturating_add_signed(delta).min(last);
    }

    /// A pick: the speed is set through `setter`, and the picker closes.
    pub fn pick(&mut self, speed: Speed, setter: &mut dyn SpeedSetter) {
        self.speed = speed;
        self.picker = false;
        setter.set_speed(speed);
    }

    /// Replaces the hit areas drawn last frame.
    pub fn set_hits(&mut self, hits: Vec<(Rect, Hit)>) {
        self.hits = hits;
    }

    /// Adds a hit area to this frame's.
    pub fn add_hit(&mut self, area: Rect, hit: Hit) {
        self.hits.push((area, hit));
    }

    /// The hit areas of the last frame.
    #[must_use]
    pub fn hits(&self) -> &[(Rect, Hit)] {
        &self.hits
    }

    /// The control under the cell `(x, y)`, from the last frame.
    #[must_use]
    pub fn hit_at(&self, x: u16, y: u16) -> Option<Hit> {
        self.hits.iter().rev().find_map(|(r, hit)| {
            let inside = x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height);
            inside.then_some(*hit)
        })
    }
}

/// The picker's index of `speed`.
fn index_of(speed: Speed) -> usize {
    Speed::PICKER.iter().position(|s| *s == speed).unwrap_or(1)
}
