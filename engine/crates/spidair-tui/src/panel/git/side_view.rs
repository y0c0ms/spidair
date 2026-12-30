//! The Git tab as a side view: the hooks the side panel calls, and the mouse.

use std::any::Any;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

use super::{DOUBLE_CLICK, GitView, Row};
use crate::panel::side::{RenderCtx, SideView, ViewIcon, ViewOverlay, ViewRequest};
use crate::panel::wheel::Wheel;

impl SideView for GitView {
    fn id(&self) -> &'static str {
        "git"
    }

    fn title(&self) -> &'static str {
        "Git"
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Git
    }

    fn meta(&self) -> String {
        match &self.status {
            Some(status) => format!(
                "{} ↑{} ↓{} · {} changed",
                status.branch,
                status.ahead,
                status.behind,
                status.changed_files()
            ),
            None => String::new(),
        }
    }

    fn loading(&self) -> bool {
        self.status.is_none() && self.reading
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, render: &RenderCtx<'_>) {
        self.icons = render.icons;
        self.draw_body(area, buf, render.theme);
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        if self.boxed.is_some() {
            return self.box_key(key);
        }
        if self.confirm.is_some() {
            return self.confirm_key(key);
        }
        if self.prompt.is_some() {
            return self.prompt_key(key);
        }
        if self.menu.is_some() {
            return self.menu_key(key);
        }
        if self.picker.is_some() {
            return self.picker_key(key);
        }
        if let Some(result) = self.graph_key(key) {
            return result;
        }
        if self.typing {
            return self.typing_key(key);
        }
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => self.leave(),
            KeyCode::Down => self.move_cursor(true),
            KeyCode::Up => self.move_cursor(false),
            KeyCode::Enter => self.enter(),
            KeyCode::Home => self.jump_cursor(true),
            KeyCode::End => self.jump_cursor(false),
            KeyCode::Char(' ') => self.act_on_cursor(),
            KeyCode::Char(c) if plain => self.char_key(c),
            _ => false,
        }
    }

    fn on_mouse(&mut self, ev: MouseEvent, _area: Rect, wheel: Wheel) -> bool {
        // A box covers the rows: a click on it must not reach the file or branch beneath it.
        if self.boxed.is_some() || self.confirm.is_some() || self.prompt.is_some() {
            return true;
        }
        if let Some(handled) = self.graph_mouse(ev, wheel) {
            return handled;
        }
        let at = Position::new(ev.column, ev.row);
        match ev.kind {
            MouseEventKind::ScrollUp => {
                self.scroll = self.scroll.saturating_sub(usize::from(wheel.rows));
                self.follow = false;
                true
            }
            MouseEventKind::ScrollDown => {
                self.scroll = self.scroll.saturating_add(usize::from(wheel.rows));
                self.follow = false;
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if self.menu.is_some() {
                    return self.menu_click(at, self.list);
                }
                if self.chip.contains(at) {
                    return self.open_picker();
                }
                if self.button.contains(at) {
                    return self.press_button();
                }
                let Some((_, row)) = self.hits.iter().find(|(y, _)| *y == ev.row).copied() else {
                    return false;
                };
                self.select(row);
                // A second click on the same row soon after the first is a double click: a branch checks out, and
                // any other row does what `enter` does.
                let now = Instant::now();
                let double = self
                    .last_click
                    .is_some_and(|(last, at)| last == row && now.saturating_duration_since(at) <= DOUBLE_CLICK);
                if double {
                    self.last_click = None;
                    return match row {
                        Row::Branch(_) => self.switch_branch(),
                        _ => self.enter(),
                    };
                }
                self.last_click = Some((row, now));
                match row {
                    Row::Header(_) | Row::Stashes => self.act_on_cursor(),
                    // A click on a branch row shows it: the graph filters to its history and the compare view opens (a
                    // double click checks it out).
                    Row::Branch(index) => self.branch_name(index).is_some_and(|name| self.show_branch(name)),
                    Row::Remote { remote, index } => self
                        .remote_branch(remote, index)
                        .is_some_and(|name| self.show_branch(name)),
                    _ => true,
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                if self.menu.is_some() {
                    self.menu = None;
                    return true;
                }
                let Some((_, row)) = self.hits.iter().find(|(y, _)| *y == ev.row).copied() else {
                    return false;
                };
                self.select(row);
                match row {
                    Row::Branch(index) => self.open_branch_menu(index, at),
                    Row::Stash(index) => self.open_stash_menu(index, at),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn take_request(&mut self) -> Option<ViewRequest> {
        self.request.take()
    }

    fn on_paste(&mut self, text: &str) -> bool {
        if let Some(boxed) = &mut self.boxed {
            return boxed.on_paste(text);
        }
        if !self.typing {
            return false;
        }
        self.filter.push_str(&text.replace(['\n', '\r'], " "));
        true
    }

    fn modal(&self) -> bool {
        self.boxed.is_some() || self.confirm.is_some() || self.prompt.is_some() || self.menu.is_some()
    }

    fn takes_esc(&self) -> bool {
        self.typing || self.graph_typing
    }

    fn takes_text(&self) -> bool {
        self.typing || self.graph_typing || self.picker.is_some()
    }

    fn slash_filters(&self) -> bool {
        true
    }

    fn overlay(&mut self) -> Option<&mut dyn ViewOverlay> {
        match &mut self.boxed {
            Some(boxed) => Some(boxed as &mut dyn ViewOverlay),
            None => None,
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
