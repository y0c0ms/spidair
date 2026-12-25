//! The copy a view switch draws its two views with: each view is drawn into a scratch buffer and blitted to its slid
//! position (see [`super::SidePanel::render_slide`]).

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

/// Copies `src` (the cells of `area`) into `dst` shifted right by `dx` columns, dropping the cells that land outside
/// `area`.
pub(super) fn blit(src: &Buffer, area: Rect, dst: &mut Buffer, dx: i32) {
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            let to = i32::from(x) + dx;
            if to < i32::from(area.x) || to >= i32::from(area.right()) {
                continue;
            }
            let to = u16::try_from(to).unwrap_or(x);
            if let (Some(s), Some(d)) = (src.cell((x, y)), dst.cell_mut((to, y))) {
                *d = s.clone();
            }
        }
    }
}
