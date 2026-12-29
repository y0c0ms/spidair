//! The Git tab as a side view: the hooks the side panel calls, and the mouse.

use std::any::Any;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

use super::step::Side;
use super::{DOUBLE_CLICK, GitView, Row};
use crate::overlay::git_commit::{Button as BoxButton, Verb as BoxVerb};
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
        action: "history",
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
        key: "alt+a",
        action: "amend the last commit",
    },
    KeyHelp {
        key: "P",
        action: "push or publish",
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
            MouseEventKind::Down(MouseButton::Left) => self.press(at),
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

    fn overlay_click(&mut self, at: Position) {
        match self.boxed.as_ref().and_then(|boxed| boxed.button_at(at)) {
            Some(BoxButton::Verb) => {
                self.submit_transfer();
            }
            Some(BoxButton::Cancel) => self.close_box(),
            None => {}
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
    /// A left press on the body: the menu, the branch name, the buttons, the commit box, else the row under it.
    fn press(&mut self, at: Position) -> bool {
        if self.menu.is_some() {
            return self.menu_click(at, self.menu_area);
        }
        if self.chip.contains(at) {
            return self.open_picker();
        }
        if self.button.contains(at) {
            self.message_focus = false;
            self.select(Row::Step);
            return self.run_step();
        }
        match self.message.button_at(at).filter(|_| self.message_area.contains(at)) {
            Some(BoxButton::Verb) => return self.press_commit(),
            Some(BoxButton::Cancel) => {
                self.message_focus = false;
                return true;
            }
            None => {}
        }
        // A click on the commit box gives it the keys; a click on the rows below gives them back.
        self.message_focus = self.message_area.contains(at);
        if self.message_focus {
            return true;
        }
        let Some((_, row)) = self.hits.iter().find(|(y, _)| *y == at.y).copied() else {
            return false;
        };
        self.select(row);
        self.leave_labels();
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
            Row::Commit { side, index } => self.open_waiting(side, index),
            // The heading names the key of its push or pull where it has one.
            Row::Waiting(side) if self.side_key(side).is_some() => self.open_transfer(match side {
                Side::Push => BoxVerb::Push,
                Side::Pull => BoxVerb::Pull,
            }),
            // A click on a branch row shows it: the graph filters to its history and the compare view opens (a
            // double click checks it out).
            Row::Branch(index) => self.branch_name(index).is_some_and(|name| self.show_branch(name)),
            Row::Remote { remote, index } => self
                .remote_branch(remote, index)
                .is_some_and(|name| self.show_branch(name)),
            _ => true,
        }
    }

    /// A key of the shown list. Its keys are its own where they have nothing to do too (see [`GitView::char_key`]).
    fn list_key(&mut self, key: KeyEvent) -> bool {
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL.union(KeyModifiers::ALT));
        match key.code {
            KeyCode::Esc => return self.leave(),
            KeyCode::Char(' ') if plain => self.act_on_cursor(),
            KeyCode::Char(c) if plain => return self.char_key(c),
            KeyCode::Char('a') if key.modifiers == KeyModifiers::ALT && !self.repo_mode() => self.ask_amend(),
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

#[cfg(test)]
mod input_tests {
    use super::super::Row;
    use super::super::tests::{render_at, repo, sample_view, screen, view_of, write};
    use super::super::waiting::{Commit as WCommit, Commits, Head as WHead, Waiting};
    use super::*;
    use crate::panel::side::ViewRequest;
    use std::path::PathBuf;

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn click_at(view: &mut GitView, column: u16, row: u16) -> bool {
        SideView::on_mouse(
            view,
            mouse(MouseEventKind::Down(MouseButton::Left), column, row),
            Rect::new(0, 0, 60, 30),
            Wheel::default(),
        )
    }

    fn find(view: &mut GitView, text: &str) -> (u16, u16) {
        let shown = screen(&render_at(view, 60, 30));
        shown
            .lines()
            .enumerate()
            .find_map(|(y, line)| {
                let (before, _) = line.split_once(text)?;
                Some((u16::try_from(before.chars().count()).ok()?, u16::try_from(y).ok()?))
            })
            .unwrap_or_else(|| panic!("no {text:?} in:\n{shown}"))
    }

    #[test]
    fn the_wheel_scrolls_the_list_down_and_up() {
        let mut view = sample_view();
        view.scroll = 0;
        view.follow = true;
        let wheel = Wheel { lines: 3, rows: 2 };
        assert!(SideView::on_mouse(
            &mut view,
            mouse(MouseEventKind::ScrollDown, 10, 10),
            Rect::new(0, 0, 60, 30),
            wheel,
        ));
        assert_eq!((view.scroll, view.follow), (2, false), "down by the wheel");
        assert!(SideView::on_mouse(
            &mut view,
            mouse(MouseEventKind::ScrollUp, 10, 10),
            Rect::new(0, 0, 60, 30),
            wheel,
        ));
        assert_eq!((view.scroll, view.follow), (0, false), "up again");
    }

    #[test]
    fn a_second_click_on_another_row_soon_is_no_double_click() {
        let dir = repo();
        write(dir.path(), "a.txt", "changed\n");
        write(dir.path(), "b.txt", "new\n");
        let mut view = view_of(dir.path());
        let (ax, ay) = find(&mut view, "a.txt");
        let (bx, by) = find(&mut view, "b.txt");
        assert!(click_at(&mut view, ax, ay));
        assert!(view.take_request().is_none(), "one click on a file only selects it");
        assert!(click_at(&mut view, bx, by));
        assert!(
            view.take_request().is_none(),
            "a click on another row is no double click, so it does not open it"
        );
    }

    #[test]
    fn a_heading_without_a_key_does_not_open_the_box() {
        let mut view = sample_view();
        {
            let status = view.status.as_mut().expect("status");
            status.changed.clear();
            status.untracked.clear();
        }
        view.waiting = Waiting {
            push: Commits {
                listed: vec![WCommit {
                    hash: "a".repeat(40),
                    short: "aaaaaaa".into(),
                    when: 1,
                    subject: "a commit".into(),
                }],
                count: 1,
            },
            head: WHead::Branch,
            apart: false,
            ..Waiting::default()
        };
        assert_eq!(view.side_key(Side::Push), None, "the step is the push itself");
        view.hits = vec![(3, Row::Waiting(Side::Push))];
        assert!(click_at(&mut view, 2, 3));
        assert!(
            view.boxed.is_none(),
            "the heading has no key, and a click on it opens nothing"
        );
    }

    #[test]
    fn a_click_on_a_remote_branch_shows_it() {
        let mut view = sample_view();
        view.hits = vec![(4, Row::Remote { remote: 0, index: 2 })];
        assert!(click_at(&mut view, 2, 4));
        assert_eq!(
            view.take_request(),
            Some(ViewRequest::OpenCompare {
                repo: PathBuf::from("/repo"),
                branch: "origin/main".into(),
                current: "main".into(),
            }),
            "the remote branch opens its compare view"
        );
    }

    #[test]
    fn alt_a_amends_only_in_a_repository_and_only_with_alt() {
        let some = sample_view();
        assert!(!some.repo_mode());
        let mut view = some;
        let ctrl_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert!(!view.list_key(ctrl_a), "ctrl+a is not the amend key");
        assert!(!view.message.options().0, "and turns no amend on");
        let alt_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT);
        assert!(view.list_key(alt_a), "alt+a in a repository asks to amend");
        assert!(view.message.options().0);
        let mut outside = sample_view();
        outside.outside = Some(PathBuf::from("/elsewhere"));
        assert!(outside.repo_mode());
        assert!(!outside.list_key(alt_a), "in the empty state alt+a is not amend");
        assert!(!outside.message.options().0);
    }
}
