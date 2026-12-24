//! The Files tab's mouse: a press on the roots row, the breadcrumb, the search field and its buttons, the filters, the
//! act row or the list. A right press on a pinned root's button unpins it. The columns are the last frame's click map
//! ([`crate::panel::files::bars::Hits`]), so a click lands on the button the operator sees.

use super::roots::{self, Kind};
use super::{FilesView, Focus, Menu, Mode};
use crate::panel::files::bars::{Act, Target, within};

impl FilesView {
    /// A left press at column `x`, row `y` of the body: the button or the list row under it.
    pub(super) fn click(&mut self, x: u16, y: u16) -> bool {
        self.already_pinned = false;
        let slots = self.slots;
        if y == slots.roots.y {
            return self.click_roots(x);
        }
        if y == slots.crumbs.y {
            return self.click_crumbs(x);
        }
        if y == slots.search.y {
            return self.click_search(x);
        }
        if y == slots.filters.y {
            return self.click_filters(x);
        }
        if slots.act.height > 0 && y == slots.act.y {
            return self.click_act(x);
        }
        self.click_list(y)
    }

    /// A press on the roots row: a root opens (the worktrees' button opens its menu), `…` opens the menu of the rest,
    /// `+ pin` pins the folder shown and `− unpin` unpins it.
    fn click_roots(&mut self, x: u16) -> bool {
        match self.bars.root_at(x) {
            Some(Target::Item(item)) => self.choose(item),
            Some(Target::Overflow) => self.open_menu(Menu::Overflow),
            Some(Target::Pin) => self.press_pin(),
            None => false,
        }
    }

    /// A press on the breadcrumb: the folder under it is gone to. While the path field is open the row is the field's.
    fn click_crumbs(&mut self, x: u16) -> bool {
        if self.focus == Focus::Path {
            return false;
        }
        match self.bars.crumb_at(x) {
            Some(path) => self.go(path),
            None => false,
        }
    }

    /// A press on the search row: the `Names` or `Contents` button sets the mode, anywhere else takes the focus.
    fn click_search(&mut self, x: u16) -> bool {
        if within(self.bars.names, x) {
            self.set_mode(Mode::Name);
        } else if within(self.bars.contents, x) {
            self.set_mode(Mode::Contents);
        }
        self.focus_search();
        true
    }

    /// A press on the filters row: the `changed only` toggle, or the sort label, which cycles.
    fn click_filters(&mut self, x: u16) -> bool {
        if within(self.bars.changed, x) {
            return self.toggle_changed();
        }
        if within(self.bars.sort, x) {
            self.cycle_sort();
            return true;
        }
        false
    }

    /// A press on the act row: `↵ open` opens the selected row, `@ attach` attaches the selected file.
    fn click_act(&mut self, x: u16) -> bool {
        match self.bars.act_at(x) {
            Some(Act::Open) => self.open() || self.open_pending,
            Some(Act::Attach) => self.attach(),
            None => false,
        }
    }

    /// A press on a list row: the first press selects it, a second press on the same row opens it.
    fn click_list(&mut self, y: u16) -> bool {
        let Some(at) = self.row_at_point(y) else {
            return false;
        };
        let again = self.pressed == Some(at) && self.index() == at;
        self.select_row(at);
        if again {
            return self.open();
        }
        self.pressed = Some(at);
        true
    }

    /// A right press on a pinned root's button: the folder is unpinned. False anywhere else.
    pub(super) fn unpin_at(&mut self, x: u16, y: u16) -> bool {
        if y != self.slots.roots.y {
            return false;
        }
        let Some(Target::Item(item)) = self.bars.root_at(x) else {
            return false;
        };
        let Some(roots::Item::Root(at)) = self.items.get(item).cloned() else {
            return false;
        };
        let Some(root) = self.roots.get(at) else {
            return false;
        };
        if root.kind != Kind::Pin {
            return false;
        }
        let path = root.path.clone();
        self.unpin(&path)
    }
}
