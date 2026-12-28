//! The shell pane at the top of the Jobs tab: an interactive shell in the session's folder (see
//! [`PanelTerminal`]), above the rows. The split between the two is the
//! operator's: dragged on the divider (the shell's bottom rule) or moved with `alt+shift+↑`/`↓`, and kept for the session.
//!
//! Focus: a click in the shell, or `enter` while the tab's selection is on the shell (`↑` from the first row reaches it),
//! gives the shell every key. `ctrl+\` (and `alt+←`) gives the keys back to the prompt; until then nothing reaches the
//! prompt, and the shell gets nothing the operator did not type into it.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::JobsView;
use crate::panel::side::panel_terminal::{PanelTerminal, default_program};
use crate::panel::side::{KeyHelp, ViewRequest};
use crate::panel::wheel::Wheel;
use crate::theme::Theme;

/// The shell pane's share of the body the tab opens with, in percent (see [`JobsView::new`]).
pub(super) const SPLIT_DEFAULT_PCT: u16 = 50;
/// The share a `alt+shift+↑`/`↓` step moves the divider by, in percent.
const SPLIT_STEP_PCT: u16 = 5;
/// The shares the divider keeps between: a shell pane never closes and never takes the whole tab.
const SPLIT_PCT_RANGE: std::ops::RangeInclusive<u16> = 10..=90;
/// The smallest shell pane: its two rules and two rows.
const SHELL_MIN_HEIGHT: u16 = 4;
/// The smallest rows area: one row and the legend. Below both minimums the tab has no shell pane.
const LIST_MIN_HEIGHT: u16 = 4;
/// How often a running shell's output is looked at; the tab redraws when the reader thread reports new output.
const SHELL_POLL: Duration = Duration::from_millis(50);

/// The shell pane's rectangle (its two rules included) and the rows' rectangle under it, for a body of `area` whose
/// shell takes `pct` percent. `None` for the shell when the body is too short for both.
pub(super) fn split(area: Rect, pct: u16) -> (Option<Rect>, Rect) {
    if area.height < SHELL_MIN_HEIGHT + LIST_MIN_HEIGHT {
        return (None, area);
    }
    let wanted = u32::from(area.height) * u32::from(pct) / 100;
    let max = area.height - LIST_MIN_HEIGHT;
    let height = u16::try_from(wanted).unwrap_or(max).clamp(SHELL_MIN_HEIGHT, max);
    let shell = Rect { height, ..area };
    let rows = Rect {
        y: area.y + height,
        height: area.height - height,
        ..area
    };
    (Some(shell), rows)
}

/// The row the divider is drawn on (the shell's lower rule), for a body of `area` at `pct`.
pub(super) fn divider_row(area: Rect, pct: u16) -> Option<u16> {
    split(area, pct).0.map(|shell| shell.bottom() - 1)
}

/// The share of `area` the shell takes when its divider is on `row`. Rounded up: [`split`] rounds the share down again,
/// so the divider lands on the row.
fn pct_for_row(area: Rect, row: u16) -> u16 {
    let height = u32::from(row.saturating_add(1).saturating_sub(area.y));
    let pct = (height * 100).div_ceil(u32::from(area.height.max(1)));
    u16::try_from(pct)
        .unwrap_or(u16::MAX)
        .clamp(*SPLIT_PCT_RANGE.start(), *SPLIT_PCT_RANGE.end())
}

/// Where the keys of the Jobs tab go: the rows, the shell as the selection (`enter` focuses it), or the shell itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum ShellFocus {
    /// The rows (or the filter) have the keys.
    #[default]
    Rows,
    /// The shell is the selection: `enter` focuses it.
    Selected,
    /// The shell has the keys until `ctrl+\` gives them back.
    Focused,
}

/// The keys the shell pane answers while it has the keys (the tab's `key_help`).
pub(super) const FOCUSED_KEYS: &[KeyHelp] = &[KeyHelp {
    key: "ctrl+\\",
    action: "back to prompt",
}];
/// The keys of the shell as the tab's selection, before `enter` focuses it.
pub(super) const SELECTED_KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "enter",
        action: "focus shell",
    },
    KeyHelp {
        key: "alt+shift+↑↓",
        action: "resize",
    },
];

/// Whether a press on the shell's divider is being dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Grip {
    /// No drag.
    #[default]
    Idle,
    /// The divider was pressed: the moves set the split until the button goes up.
    Dragging,
}

/// The keys that give the shell back to the prompt: `ctrl+\` and `alt+←`. Without the kitty keyboard protocol `ctrl+\`
/// arrives as `ctrl+4` (crossterm's reading of the byte 0x1c).
fn is_leave(key: KeyEvent) -> bool {
    (matches!(key.code, KeyCode::Char('\\' | '4')) && key.modifiers == KeyModifiers::CONTROL)
        || (key.code == KeyCode::Left && key.modifiers == KeyModifiers::ALT)
}

impl JobsView {
    /// Starts the shell if it is not running (a shell that ended starts again) and gives it the keys.
    pub(super) fn focus_shell(&mut self) {
        if !self.shell.is_running() {
            self.shell.start();
        }
        self.shell_focus = ShellFocus::Focused;
    }

    /// A key while the shell has the keys: `ctrl+\` and `alt+←` give them back to the prompt; `enter` restarts a shell
    /// that ended; every other key goes to the shell.
    pub(super) fn shell_key(&mut self, key: KeyEvent) -> bool {
        if is_leave(key) {
            self.shell_focus = ShellFocus::Selected;
            self.request = Some(ViewRequest::GivePromptKeys);
        } else if self.shell.is_running() {
            self.shell.key(key);
        } else if key.code == KeyCode::Enter {
            self.shell.start();
        }
        true
    }

    /// Pasted text while the shell has the keys: one paste into it.
    pub(super) fn shell_paste(&mut self, text: &str) -> bool {
        if self.shell_focus != ShellFocus::Focused {
            return false;
        }
        self.shell.paste(text);
        true
    }

    /// `alt+shift+↑`/`↓`: the divider moves a step up (the shell gets smaller) or down.
    pub(super) fn split_key(&mut self, key: KeyEvent) -> bool {
        if self.shell_shown.is_none() || key.modifiers != (KeyModifiers::ALT | KeyModifiers::SHIFT) {
            return false;
        }
        match key.code {
            KeyCode::Up => self.resize_split(-i32::from(SPLIT_STEP_PCT)),
            KeyCode::Down => self.resize_split(i32::from(SPLIT_STEP_PCT)),
            _ => return false,
        }
        true
    }

    fn resize_split(&mut self, delta: i32) {
        let pct = i32::from(self.split_pct) + delta;
        self.split_pct = u16::try_from(pct)
            .unwrap_or(0)
            .clamp(*SPLIT_PCT_RANGE.start(), *SPLIT_PCT_RANGE.end());
    }

    /// A mouse event over the shell pane or its divider: the press on the divider starts a drag of it, a press in the
    /// shell focuses it, the wheel scrolls its scrollback. `None` for every other event (the rows take it).
    pub(super) fn shell_mouse(&mut self, ev: MouseEvent, area: Rect, wheel: Wheel) -> Option<bool> {
        let (shell, _) = split(area, self.split_pct);
        let shell = shell?;
        let divider = shell.bottom() - 1;
        let inside = ev.row >= shell.y && ev.row < divider;
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) if ev.row == divider => {
                self.grip = Grip::Dragging;
                Some(true)
            }
            MouseEventKind::Drag(MouseButton::Left) if self.grip == Grip::Dragging => {
                self.split_pct = pct_for_row(area, ev.row);
                Some(true)
            }
            MouseEventKind::Up(MouseButton::Left) if self.grip == Grip::Dragging => {
                self.grip = Grip::Idle;
                Some(true)
            }
            MouseEventKind::Down(MouseButton::Left) if inside => {
                self.focus_shell();
                Some(true)
            }
            MouseEventKind::ScrollUp if inside => {
                self.shell.scroll_by(isize::from(wheel.rows));
                Some(true)
            }
            MouseEventKind::ScrollDown if inside => {
                self.shell.scroll_by(-isize::from(wheel.rows));
                Some(true)
            }
            _ => None,
        }
    }

    /// Draws the shell pane into `shell` when the body has room for it, and records that it is shown.
    pub(super) fn draw_shell(&mut self, shell: Option<Rect>, buf: &mut Buffer, theme: &Theme) {
        self.shell_shown = shell;
        match shell {
            Some(rect) => self
                .shell
                .draw(rect, buf, theme, self.shell_focus == ShellFocus::Focused),
            None => self.shell_focus = ShellFocus::Rows,
        }
    }

    /// The shell's output or exit since the last look, as the tab's redraw (only while the tab is shown).
    pub(super) fn tick_shell(&mut self, shown: bool) -> bool {
        shown && (self.shell.poll() | self.shell.take_dirty())
    }

    /// When the tab next looks at the shell: every [`SHELL_POLL`] while a shell runs in the tab that is shown.
    pub(super) fn shell_deadline(&self, now: Instant, shown: bool) -> Option<Instant> {
        (shown && self.shell.is_running()).then(|| now + SHELL_POLL)
    }

    /// The tab lost the keys: the shell gives them up too.
    pub(super) fn lose_shell_focus(&mut self) {
        self.unfocus_shell();
    }

    /// The shell gives the keys up; it stays the selection.
    fn unfocus_shell(&mut self) {
        if self.shell_focus == ShellFocus::Focused {
            self.shell_focus = ShellFocus::Selected;
        }
    }

    /// Ends the shell and its process group now (the app does it on `/restart`, a session switch and the operator's
    /// quit, the last one through the view's drop).
    pub fn stop_shell(&mut self) {
        self.shell.stop();
        self.unfocus_shell();
    }

    /// The folder the shell starts in (the session's). A shell running in another folder is ended.
    pub fn set_shell_cwd(&mut self, cwd: PathBuf) {
        self.shell.set_cwd(cwd);
    }

    /// The shell of a new view: the platform default program, in the process's folder. The host gives the program the
    /// Settings choice names (see [`JobsView::set_shell_program`]).
    pub(super) fn default_shell() -> PanelTerminal {
        PanelTerminal::new(default_program(), std::env::current_dir().unwrap_or_default())
    }

    /// The program the next shell start runs: the host's choice of `jobs.shell` or `SPIDAIR_SHELL`. A shell that runs keeps
    /// its program until it ends.
    pub fn set_shell_program(&mut self, program: String) {
        self.shell.set_program(program);
    }
}

#[cfg(test)]
#[path = "shell_tests.rs"]
mod tests;
