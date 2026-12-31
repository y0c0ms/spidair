//! The mouse and the keys of the Browser tab: from the terminal's events to the browser's.

use std::time::{Duration, Instant};

use super::{
    Button, Key, KeyCode, KeyEvent, KeyModifiers, LiveBrowser, Mods, MouseEvent, Position, State, ViewRequest,
};
use crossterm::event::{MouseButton, MouseEventKind};

/// Wheel events closer together than this are one turn of the wheel.
const TURN: Duration = Duration::from_millis(30);
/// How many events a terminal sends for a notch of the wheel (three lines); a browser scrolls about as far for one step.
const LINES: u8 = 3;

/// Counts the terminal's wheel events into the browser's steps: the first of a turn counts at once, then every third.
#[derive(Debug, Default)]
pub(super) struct Notches {
    last: Option<Instant>,
    lines: u8,
}

impl Notches {
    /// Whether the event at `now` is a step.
    fn step(&mut self, now: Instant) -> bool {
        let goes_on = self.last.is_some_and(|last| now.saturating_duration_since(last) < TURN);
        self.last = Some(now);
        self.lines = if goes_on { (self.lines + 1) % LINES } else { 0 };
        self.lines == 0
    }
}

fn mods(modifiers: KeyModifiers) -> Mods {
    Mods {
        ctrl: modifiers.contains(KeyModifiers::CONTROL),
        alt: modifiers.contains(KeyModifiers::ALT),
        shift: modifiers.contains(KeyModifiers::SHIFT),
    }
}

/// The browser's key for the terminal's; `None` for one it has no use for (a lock key).
fn key_of(code: KeyCode) -> Option<Key> {
    Some(match code {
        KeyCode::Char(c) => Key::Char(c),
        KeyCode::F(n) => Key::F(n),
        KeyCode::Enter => Key::Enter,
        KeyCode::Tab | KeyCode::BackTab => Key::Tab,
        KeyCode::Esc => Key::Esc,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Delete => Key::Delete,
        KeyCode::Insert => Key::Insert,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        _ => return None,
    })
}

impl LiveBrowser {
    /// A key while the tab has the keys: the browser's, `ctrl+\` excepted. Without a browser, Enter asks for one.
    pub(super) fn press(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // A terminal without the newer key reports sends the byte 0x1c, which reads as Ctrl+4.
        if ctrl && matches!(key.code, KeyCode::Char('\\' | '4')) {
            self.keys = false;
            self.request = Some(ViewRequest::GivePromptKeys);
            return true;
        }
        // The foot names this key: the page never gets it, also when it has no keys yet.
        if key.code == KeyCode::F(6) && key.modifiers == KeyModifiers::SHIFT && self.close_browser() {
            return true;
        }
        let State::Running(desk) = &self.state else {
            if key.code == KeyCode::Enter && !matches!(self.state, State::Starting(_)) {
                self.ask_to_open(Instant::now());
                return true;
            }
            // A letter typed while the tab has the keys is not for the prompt; `?` lists the keys.
            let plain = !ctrl && !key.modifiers.contains(KeyModifiers::ALT);
            return plain && matches!(key.code, KeyCode::Char(c) if c != '?');
        };
        let desk = std::sync::Arc::clone(desk);
        self.keys = true;
        self.take_size(&desk);
        self.own_input();
        // A browser that shares the operator's clipboard pastes by itself, pictures too.
        if ctrl && !self.shared_clipboard && matches!(key.code, KeyCode::Char('v' | 'V')) {
            // A failing clipboard reader leaves the browser its own clipboard.
            if let Ok(Some(text)) = (self.read_clipboard)() {
                desk.paste(text);
                return true;
            }
        }
        if let Some(code) = key_of(key.code) {
            let mut mods = mods(key.modifiers);
            mods.shift |= key.code == KeyCode::BackTab;
            desk.key(code, mods);
        }
        true
    }

    /// Whether the browser's own paste (Ctrl+V) gives `text`: it shares the operator's clipboard and `text` is what is on it.
    pub(super) fn browser_pastes(shared: bool, clipboard: Option<&str>, text: &str) -> bool {
        let lines = |text: &str| text.replace("\r\n", "\n").replace('\r', "\n");
        shared && clipboard.is_some_and(|clipboard| lines(clipboard) == lines(text))
    }

    pub(super) fn paste(&mut self, text: &str) -> bool {
        let Some(desk) = self.desk().map(std::sync::Arc::clone) else {
            return false;
        };
        self.own_input();
        let clipboard = self
            .shared_clipboard
            .then(|| (self.read_clipboard)().ok().flatten())
            .flatten();
        if Self::browser_pastes(self.shared_clipboard, clipboard.as_deref(), text) {
            let ctrl = Mods {
                ctrl: true,
                ..Mods::default()
            };
            desk.key(Key::Char('v'), ctrl);
        } else {
            desk.paste(text.to_owned());
        }
        true
    }

    /// The display's pixel under a position in cells.
    pub(super) fn pixel(&self, (column, row): (f32, f32)) -> (u16, u16) {
        let along = |at: f32, start: u16, cells: u16, cell: u16| {
            let last = f32::from(cells) * f32::from(cell) - 1.0;
            ((at - f32::from(start)) * f32::from(cell)).clamp(0.0, last.max(0.0))
        };
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to the page's pixels, which fit a u16"
        )]
        let whole = |pixels: f32| pixels as u16;
        (
            whole(along(column, self.page.x, self.page.width, self.cell.0)),
            whole(along(row, self.page.y, self.page.height, self.cell.1)),
        )
    }

    /// The button on the screen: it lets the agent go on, or opens the browser.
    fn press_button(&mut self, now: Instant) {
        if self.agent.paused.is_some() && self.is_running() {
            self.resume = true;
        } else if !self.is_running() {
            self.ask_to_open(now);
        }
    }

    pub(super) fn pointer_event(&mut self, event: MouseEvent, at: (f32, f32), now: Instant) {
        let cell = Position::new(event.column, event.row);
        if self.held.is_none() && self.button.contains(cell) {
            if event.kind == MouseEventKind::Up(MouseButton::Left) {
                self.press_button(now);
            }
            return;
        }
        if self.held.is_none()
            && let Some(which) = self.foot.iter().position(|button| button.contains(cell))
        {
            match (event.kind, which) {
                (MouseEventKind::Up(MouseButton::Left), 0) => self.hide = true,
                (MouseEventKind::Up(MouseButton::Left), _) => _ = self.close_browser(),
                _ => {}
            }
            return;
        }
        let Some(desk) = self.desk().map(std::sync::Arc::clone) else {
            return;
        };
        self.over = self.page.contains(cell);
        self.take_size(&desk);
        let (x, y) = self.pixel(at);
        desk.point(x, y);
        let mods = mods(event.modifiers);
        let mut wheel = |right: i32, down: i32| {
            if self.wheel.step(now) {
                desk.wheel(right, down, mods);
            }
        };
        match event.kind {
            MouseEventKind::Down(button) => {
                let button = button_of(button);
                self.keys = true;
                self.held = Some(button);
                self.own_input();
                desk.button(button, true, mods);
            }
            MouseEventKind::Up(button) => {
                self.held = None;
                desk.button(button_of(button), false, mods);
            }
            MouseEventKind::ScrollDown => wheel(0, 1),
            MouseEventKind::ScrollUp => wheel(0, -1),
            MouseEventKind::ScrollLeft => wheel(-1, 0),
            MouseEventKind::ScrollRight => wheel(1, 0),
            MouseEventKind::Moved | MouseEventKind::Drag(_) => {}
        }
        self.show_pointer();
    }
}

fn button_of(button: MouseButton) -> Button {
    match button {
        MouseButton::Left => Button::Left,
        MouseButton::Middle => Button::Middle,
        MouseButton::Right => Button::Right,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_lines_at_once_are_one_step_and_single_lines_are_a_step_each() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut notches = Notches::default();
        let steps = |notches: &mut Notches, times: &[u64]| times.iter().filter(|ms| notches.step(at(**ms))).count();
        assert_eq!(steps(&mut notches, &[0, 0, 1]), 1, "a notch");
        assert_eq!(steps(&mut notches, &[100, 100, 101]), 1, "the next notch");
        assert_eq!(steps(&mut notches, &[200, 210, 220, 230, 240, 250]), 2, "a touchpad");
        assert_eq!(
            steps(&mut notches, &[400, 500, 600]),
            3,
            "a terminal that sends one event a notch"
        );
        assert_eq!(
            steps(&mut notches, &[1000, 1030, 1060]),
            3,
            "as slow as that is no turn"
        );
    }
}
