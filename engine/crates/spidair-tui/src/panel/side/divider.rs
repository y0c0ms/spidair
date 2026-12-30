//! The side panel's divider: the panel's left columns, drawn plain or lit while a drag moves it, and the columns that
//! grab it (see [`divider_at`]).

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;

use super::SidePanel;
use crate::prompt_frame::icons::IconMode;
use crate::theme::{Theme, Token};

/// The columns the divider takes: the panel's left columns (a press or drag on either one grabs it).
pub(crate) const DIVIDER_COLS: u16 = 2;

/// The glyphs of the divider's columns, left and right: a double line (`║`) in the left one and a blank in the right
/// one. Both columns stay grab zones. Ascii: a bar and a blank.
fn divider_glyphs(icons: IconMode) -> [&'static str; 2] {
    match icons {
        IconMode::Ascii => ["|", " "],
        IconMode::Nerd | IconMode::Unicode => ["║", " "],
    }
}

/// Whether column `col` grabs the divider: the divider's columns and the column left of them. A one-cell target is a
/// cell nobody hits on the first try, and nothing on screen says the divider can be dragged at all.
pub(crate) fn divider_at(col: u16, area: Rect) -> bool {
    col.saturating_add(1) >= area.x && col < area.x.saturating_add(DIVIDER_COLS)
}

impl SidePanel {
    /// Draws the divider over the panel's left columns: the double line in the focus colour, or in the accent colour while
    /// a drag moves it. The rail keeps one column (its icons start right after the divider).
    pub(super) fn draw_divider(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let divider = if self.focused {
            Token::BorderAccent
        } else {
            Token::BorderMuted
        };
        let (glyphs, style) = if self.dragging {
            (
                divider_glyphs(self.icons),
                theme.fg(Token::Accent).add_modifier(Modifier::BOLD),
            )
        } else {
            (divider_glyphs(self.icons), theme.fg(divider))
        };
        let cols = if self.shows_rail() { 1 } else { DIVIDER_COLS };
        for x in area.x..area.x + cols {
            let glyph = glyphs[usize::from(x - area.x)];
            for y in area.y..area.bottom() {
                buf.set_stringn(x, y, glyph, 1, style);
            }
        }
    }
}
