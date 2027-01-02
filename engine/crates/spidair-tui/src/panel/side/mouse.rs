//! The side panel's mouse: icon clicks select a view, the header wheel steps, a divider press starts a resize drag, the
//! rail's clicks expand it, and the rest goes to the view. The rules are [`SidePanel::handle_mouse`]'s; the panel's
//! state and keys are in [`super`].

use super::{
    DIVIDER_COLS, KeyModifiers, Layout, MouseButton, MouseEvent, MouseEventKind, MouseOutcome, Position, Rect,
    SidePanel, WIDTH_MAX_PCT, divider_at,
};

impl SidePanel {
    /// Handles a mouse event: icon clicks select, header wheel steps, a divider press starts a resize drag (the
    /// width follows the mouse until the button goes up), and the body goes to the view. The panel is taken to be
    /// flush with the right edge of the screen when it turns a column into a percentage.
    pub fn handle_mouse(&mut self, ev: MouseEvent) -> MouseOutcome {
        let Some(l) = self.layout else {
            return MouseOutcome::Ignored;
        };
        let pos = Position::new(ev.column, ev.row);
        if l.rail != self.shows_rail() {
            return MouseOutcome::Ignored;
        }
        if l.rail {
            return self.rail_or_main_mouse(ev, l, pos);
        }
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) if l.button.contains(pos) => {
                self.set_collapsed(true);
                MouseOutcome::Consumed
            }
            MouseEventKind::Down(MouseButton::Left)
                if !self.takes_over()
                    && divider_at(ev.column, l.area)
                    && ev.row >= l.area.y
                    && ev.row < l.area.bottom() =>
            {
                self.dragging = true;
                MouseOutcome::Resize(self.resize_to(ev.column, l.area))
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => {
                MouseOutcome::Resize(self.resize_to(ev.column, l.area))
            }
            MouseEventKind::Up(MouseButton::Left) if self.dragging => {
                self.dragging = false;
                MouseOutcome::Consumed
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if l.header.contains(pos) => {
                self.step(if ev.kind == MouseEventKind::ScrollUp { -1 } else { 1 });
                MouseOutcome::Consumed
            }
            MouseEventKind::Down(MouseButton::Left) if l.header.contains(pos) => {
                self.header_click(pos);
                MouseOutcome::Consumed
            }
            // The app gives the column the keys for a click in its body.
            MouseEventKind::Down(MouseButton::Left) if self.line_area.contains(pos) => {
                self.path_line_click(pos.y);
                MouseOutcome::Consumed
            }
            MouseEventKind::Down(MouseButton::Left) if self.press_item_button(pos) => MouseOutcome::Consumed,
            // The wheel over the path line is the view's, as over the rest of the tab.
            _ if l.body.contains(pos) || self.line_area.contains(pos) => {
                // Ctrl+wheel zooms the Canvas tab only while the column has the keys. Without them it is still the column's
                // (the transcript does not scroll), and it does nothing.
                let ctrl_wheel = ev.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(ev.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown);
                if ctrl_wheel && !self.focused() {
                    return MouseOutcome::Consumed;
                }
                let wheel = self.wheel;
                let used = self.active_mut().is_some_and(|view| view.on_mouse(ev, l.body, wheel));
                if used {
                    MouseOutcome::Consumed
                } else {
                    MouseOutcome::Ignored
                }
            }
            _ => MouseOutcome::Ignored,
        }
    }

    /// A mouse event while the rail shows: on a main view's icon, or the rail's own.
    fn rail_or_main_mouse(&mut self, ev: MouseEvent, l: Layout, pos: Position) -> MouseOutcome {
        if let Some(i) = self.main_hits.iter().find(|(_, r)| r.contains(pos)).map(|&(i, _)| i) {
            return match ev.kind {
                MouseEventKind::Down(MouseButton::Left) => MouseOutcome::MainView(i),
                _ => MouseOutcome::Consumed,
            };
        }
        self.rail_mouse(ev, l, pos)
    }

    /// A click on the header strip chooses that tab and hands it the keys, as `alt+1`..`alt+9` does — the tab already
    /// open too, so a click on the tab in front gives the column the keys the operator means for it. Putting the column
    /// away is the collapse button's job (and `alt+\`), never a click on a tab: a click there that made the column
    /// vanish reads as a click the app did not see. A click beside the glyphs changes nothing.
    fn header_click(&mut self, pos: Position) {
        let Some(i) = self.hits.iter().find(|(_, r)| r.contains(pos)).map(|&(i, _)| i) else {
            return;
        };
        self.keys.take(super::KeyOwner::Side);
        self.ask();
        self.select_index(i);
    }

    /// A mouse event while the rail shows: a click on an icon expands on that tab, on the button on the current tab;
    /// either way the column comes back with the keys (as it does from a click on the expanded header), so the tab that
    /// was chosen is on screen and takes what is typed next. The rest of the rail swallows clicks and the wheel (no tab
    /// step, no scroll, no resize drag).
    fn rail_mouse(&mut self, ev: MouseEvent, l: Layout, pos: Position) -> MouseOutcome {
        if !l.area.contains(pos) {
            return MouseOutcome::Ignored;
        }
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let hit = self.hits.iter().find(|(_, r)| r.contains(pos)).map(|&(i, _)| i);
                if let Some(i) = hit {
                    // The tab chosen is the one shown: a column that takes keys must be drawn (a view with nothing to
                    // show yet is no reason to drop the click). On a narrow screen that is the takeover.
                    self.expand_on_ask();
                    self.keys.take(super::KeyOwner::Side);
                    self.select_index(i);
                } else if l.button.contains(pos) {
                    // Expand from the rail gives the column back with its keys, so the tab it was on is on screen even
                    // when it has nothing to show yet (the button looked dead when the column was then not drawn).
                    self.expand_on_ask();
                    self.keys.take(super::KeyOwner::Side);
                }
                MouseOutcome::Consumed
            }
            MouseEventKind::Up(_)
            | MouseEventKind::Down(_)
            | MouseEventKind::Drag(_)
            | MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown => MouseOutcome::Consumed,
            _ => MouseOutcome::Ignored,
        }
    }

    /// The width in percent for a divider at `col` (the panel's right edge is `area.right()`), applied. A column left of
    /// the divider — the grab zone reaches one cell into the transcript — is the divider's own: a press there must not
    /// nudge the width before the drag has moved.
    fn resize_to(&mut self, col: u16, area: Rect) -> u16 {
        let col = if divider_at(col, area) { area.x } else { col };
        let total = u32::from(area.right());
        if total == 0 {
            return self.width_pct;
        }
        // The pointer is on the divider's first column or the one after: the panel's width is the columns from the pointer
        // on, less the extra divider column that `width` adds back.
        let cols = total
            .saturating_sub(u32::from(col))
            .saturating_sub(u32::from(DIVIDER_COLS - 1));
        let pct = cols * 100 / total;
        self.set_width_pct(u16::try_from(pct).unwrap_or(WIDTH_MAX_PCT));
        self.width_pct
    }

    /// Tells the panel whether the app is dragging its divider, so the divider is drawn lit until the button goes up.
    pub fn set_dragging(&mut self, dragging: bool) {
        self.dragging = dragging;
    }
}
