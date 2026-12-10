//! Design B, inline: the run tree drawn across the transcript column above the editor, with no side column. The
//! header and one line per visible run (the rail's rows, guides, toggles and effects), then a divider labelled with
//! the selected run, its head and its recent activity. Everything is drawn by the rail's helpers.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::rail::{self, TREE_PCT};
use super::{State, Target};
use crate::prompt_frame::icons::IconMode;
use crate::theme::{Theme, Token};

/// Draws the inline panel into `area` and registers its mouse targets.
pub(super) fn render(st: &mut State, area: Rect, buf: &mut Buffer, theme: &Theme, mode: IconMode) {
    rail::clear(area, buf);
    if area.width < 8 || area.height < 3 {
        return;
    }
    let spin = st.spinner();
    rail::put(buf, area, 0, &rail::header(st, spin, theme, area.width, mode));
    let body = area.height - 1;
    let tree_rows = if body < 8 {
        body
    } else {
        (body * TREE_PCT / 100).clamp(3, body - 4)
    };
    let tree = Rect::new(area.x, area.y + 1, area.width, tree_rows);
    rail::render_tree(st, spin, tree, buf, theme, mode);
    if body > tree_rows {
        let y = tree.bottom();
        let label = st.selected.clone().unwrap_or_default();
        rail::divider(Rect::new(area.x, y, area.width, 1), &label, buf, theme);
        // The rule has no border column to join: start it with a plain dash, not the rail's `├`.
        buf[(area.x, y)].set_symbol("─");
        let detail = Rect::new(area.x, y + 1, area.width, area.bottom().saturating_sub(y + 1));
        render_activity(st, spin, detail, buf, theme, mode);
    }
}

/// The selected run's head, its question, then as much recent activity as fits (scrolled by `log_back`).
fn render_activity(st: &mut State, spin: &'static str, rect: Rect, buf: &mut Buffer, theme: &Theme, mode: IconMode) {
    st.hit(rect, Target::Log);
    let Some(n) = st.selected_node() else {
        rail::put(
            buf,
            rect,
            0,
            &Line::styled("click a run to see its activity", theme.fg(Token::Dim)),
        );
        return;
    };
    let id = n.id.clone();
    let mut lines = rail::detail_head(st, n, spin, theme, rect.width, mode);
    if let Some(q) = &n.question {
        let spans = vec![Span::styled(format!("? {q}"), theme.fg(Token::Warning))];
        lines.push(Line::from(rail::truncate(spans, usize::from(rect.width))));
    }
    rail::write_with_activity(st, &id, lines, rect, buf, theme);
}
