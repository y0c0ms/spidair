//! The Git tab as a side view: the hooks the side panel calls, and the mouse.

use std::any::Any;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

use super::{DOUBLE_CLICK, GitView, Row};
use crate::panel::image::ImageView;
use crate::panel::side::{KeyHelp, RenderCtx, SideView, ViewIcon, ViewOverlay, ViewRequest};
use crate::panel::wheel::Wheel;

/// The keys the changes list answers (the default pane). Its `esc` is not listed: the panel's foot names the way back to
/// the prompt first (`esc back to prompt`). `enter`, `g` and `/` come next, so a narrow foot still shows them.
const CHANGES_KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "enter",
        action: "open",
    },
    KeyHelp {
        key: "g",
        action: "graph",
    },
    KeyHelp {
        key: "/",
        action: "filter",
    },
    KeyHelp {
        key: "space",
        action: "stage",
    },
    KeyHelp {
        key: "a",
        action: "stage all",
    },
    KeyHelp {
        key: "u",
        action: "unstage",
    },
    KeyHelp {
        key: "x",
        action: "discard",
    },
    KeyHelp {
        key: "c",
        action: "commit",
    },
    KeyHelp {
        key: "P",
        action: "push",
    },
    KeyHelp {
        key: "p",
        action: "pull",
    },
    KeyHelp {
        key: "f",
        action: "fetch",
    },
    KeyHelp {
        key: "b",
        action: "branches",
    },
    KeyHelp {
        key: "+ -",
        action: "box size",
    },
];
/// The keys the commit message box answers while it has the focus.
const MESSAGE_KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "esc",
        action: "leave",
    },
    KeyHelp {
        key: "enter",
        action: "commit",
    },
    KeyHelp {
        key: "ctrl+enter",
        action: "commit & push",
    },
    KeyHelp {
        key: "alt+enter",
        action: "new line",
    },
    KeyHelp {
        key: "alt+a",
        action: "amend",
    },
    KeyHelp {
        key: "alt+s",
        action: "sign-off",
    },
];
/// The keys the graph pane answers while `g` has it open.
const GRAPH_KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "j k",
        action: "move",
    },
    KeyHelp {
        key: "g",
        action: "back",
    },
    KeyHelp {
        key: "enter",
        action: "open",
    },
    KeyHelp {
        key: "m",
        action: "menu",
    },
    KeyHelp {
        key: "F",
        action: "filter",
    },
    KeyHelp {
        key: "/",
        action: "search",
    },
];
/// The keys of the empty state and of the repository list: the changes' keys have nothing to act on there.
const OUTSIDE_KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "I",
        action: "git init here",
    },
    KeyHelp {
        key: "enter",
        action: "pick",
    },
    KeyHelp {
        key: "R",
        action: "list again",
    },
    KeyHelp {
        key: "r",
        action: "reload",
    },
];
/// The keys of the repository list opened with `R` in a repository.
const REPO_LIST_KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "enter",
        action: "pick",
    },
    KeyHelp {
        key: "R",
        action: "list again",
    },
    KeyHelp {
        key: "esc",
        action: "back",
    },
];
/// The keys the branch overlay answers while `b` has it open.
const BRANCH_KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "esc",
        action: "close",
    },
    KeyHelp {
        key: "enter",
        action: "compare",
    },
    KeyHelp {
        key: "S",
        action: "switch",
    },
    KeyHelp {
        key: "m",
        action: "menu",
    },
    KeyHelp {
        key: "l",
        action: "remotes",
    },
    KeyHelp {
        key: "space",
        action: "stash",
    },
    KeyHelp {
        key: "r",
        action: "reload",
    },
];
/// The keys the branch picker answers while `B` has it open; any other character filters.
const PICKER_KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "esc",
        action: "close",
    },
    KeyHelp {
        key: "enter",
        action: "check out",
    },
    KeyHelp {
        key: "type",
        action: "filter",
    },
];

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

    fn shows_picture(&self) -> bool {
        self.graph_image.as_ref().is_some_and(ImageView::on_terminal)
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

    /// The pane that has the keys, as [`GitView::key_help`] picks its list. Tab does not move between them yet.
    fn pane(&self) -> Option<&'static str> {
        Some(if self.message_focus {
            "message"
        } else if self.graph_focus {
            "graph"
        } else if self.branches_focus {
            "branches"
        } else {
            "changes"
        })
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
        if self.message_focus {
            return self.message_key(key);
        }
        if let Some(result) = self.graph_key(key) {
            return result;
        }
        // The graph is the whole body: the changes' keys have nothing on screen to act on.
        if self.graph_focus {
            return false;
        }
        if self.typing {
            return self.typing_key(key);
        }
        self.list_key(key)
    }

    fn on_mouse(&mut self, ev: MouseEvent, _area: Rect, wheel: Wheel) -> bool {
        // A box covers the rows: a click on it must not reach the file or branch beneath it.
        if self.boxed.is_some() || self.confirm.is_some() || self.prompt.is_some() {
            return true;
        }
        if let Some(handled) = self.graph_mouse(ev, wheel) {
            return handled;
        }
        if let Some(handled) = self.box_mouse(ev) {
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
                    return self.menu_click(at, self.menu_area);
                }
                if self.chip.contains(at) {
                    return self.open_picker();
                }
                // A click on the commit box gives it the keys; a click on the rows below gives them back.
                self.message_focus = self.message_area.contains(at);
                if self.message_focus {
                    return true;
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
                        Row::NewBranch | Row::Pick(_) => self.pick(),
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

    fn set_foot_keys(&mut self, shown: bool) {
        self.foot_keys = shown;
    }

    fn key_help(&self) -> &'static [KeyHelp] {
        if self.picker.is_some() {
            PICKER_KEYS
        } else if self.outside.is_some() {
            OUTSIDE_KEYS
        } else if self.repo_list_open {
            REPO_LIST_KEYS
        } else if self.message_focus {
            MESSAGE_KEYS
        } else if self.graph_focus {
            GRAPH_KEYS
        } else if self.branches_focus {
            BRANCH_KEYS
        } else {
            CHANGES_KEYS
        }
    }

    /// Pasted text goes to the field that has the keys, the same order as [`GitView::on_key`] asks them.
    fn on_paste(&mut self, text: &str) -> bool {
        let line = || text.replace(['\n', '\r'], " ");
        if let Some(boxed) = &mut self.boxed {
            boxed.on_paste(text)
        } else if self.confirm.is_some() {
            false
        } else if let Some(prompt) = &mut self.prompt {
            prompt.text.push_str(line().trim_end());
            true
        } else if self.menu.is_some() {
            false
        } else if let Some(picker) = &mut self.picker {
            picker.filter.push_str(line().trim_end());
            self.first_pick();
            true
        } else if self.message_focus {
            self.message.on_paste(text)
        } else if self.graph_typing {
            self.graph_search.push_str(line().trim_end());
            self.graph_cursor = 0;
            true
        } else if self.typing {
            self.filter.push_str(&line());
            true
        } else {
            false
        }
    }

    fn modal(&self) -> bool {
        self.boxed.is_some() || self.confirm.is_some() || self.prompt.is_some() || self.menu.is_some()
    }

    fn takes_esc(&self) -> bool {
        self.typing
            || self.graph_typing
            || self.message_focus
            || self.graph_focus
            || self.branches_focus
            || self.picker.is_some()
            || self.repo_list_open
    }

    fn takes_text(&self) -> bool {
        self.typing || self.graph_typing || self.message_focus || self.picker.is_some() || self.prompt.is_some()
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

impl GitView {
    /// A key of the shown list. Its keys are its own where they have nothing to do too (see [`GitView::char_key`]).
    fn list_key(&mut self, key: KeyEvent) -> bool {
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL.union(KeyModifiers::ALT));
        match key.code {
            KeyCode::Esc => return self.leave(),
            KeyCode::Char(' ') if plain => self.act_on_cursor(),
            KeyCode::Char(c) if plain => return self.char_key(c),
            KeyCode::Down => self.move_cursor(true),
            KeyCode::Up => self.move_cursor(false),
            KeyCode::Enter => self.enter(),
            KeyCode::Home => self.jump_cursor(true),
            KeyCode::End => self.jump_cursor(false),
            _ => return false,
        };
        true
    }

    /// The mouse over the commit box's top rule: a press takes the drag that sets the box's height from the pointer, and
    /// the drag and its release are the rule's. `None` for any other event.
    fn box_mouse(&mut self, ev: MouseEvent) -> Option<bool> {
        let area = self.message_area;
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left)
                if self.menu.is_none()
                    && area.height > 0
                    && ev.row == area.y
                    && area.contains(Position::new(ev.column, ev.row)) =>
            {
                self.dragging = true;
                Some(true)
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => {
                // The box follows the pointer: its height is the distance from the pointer to its bottom.
                self.box_rows = area.bottom().saturating_sub(ev.row).max(1);
                Some(true)
            }
            MouseEventKind::Up(MouseButton::Left) if self.dragging => {
                self.dragging = false;
                Some(true)
            }
            _ => None,
        }
    }

    /// The keys of the focused pane as one line, the form the panel's foot prints them in (see `SideView::key_help`).
    pub(super) fn key_line(&self) -> String {
        self.key_help()
            .iter()
            .map(|key| format!("{} {}", key.key, key.action))
            .collect::<Vec<_>>()
            .join(" · ")
    }
}
