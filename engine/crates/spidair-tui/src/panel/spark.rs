//! Design C, spark: the rail's frame with one row per lead. A row shows the lead's status and name, then a strip with
//! one glyph per worker (status-coloured; running workers spin), `done/total` and the lead's elapsed time. The
//! workers are not rows: they are the strip's cells, each a mouse target. The selected run's detail sits below a
//! divider, drawn by the rail's helpers.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use spidair_subagents::{RunNode, RunStatus};

use super::rail::{self, Part, TREE_PCT};
use super::{Effect, State, Target, fmt_elapsed, role_glyph, role_of, row_label, state_glyph, state_kind};
use crate::prompt_frame::icons::IconMode;
use crate::theme::{Theme, Token};

/// Columns a spark row keeps for its worker strip before the lead's label takes any.
const STRIP_ROOM: u16 = 5;

/// Draws the spark panel into `area` and registers its mouse targets.
pub(super) fn render(st: &mut State, area: Rect, buf: &mut Buffer, theme: &Theme, mode: IconMode) {
    if !rail::frame(area, buf, theme) {
        return;
    }
    let inner = Rect::new(area.x + 2, area.y, area.width - 3, area.height);
    let spin = st.spinner();
    rail::put(buf, inner, 0, &rail::header(st, spin, theme, inner.width, mode));
    let body = area.height - 1;
    let list_rows = if body < 8 {
        body
    } else {
        (body * TREE_PCT / 100).clamp(3, body - 4)
    };
    let list = Rect::new(inner.x, inner.y + 1, inner.width, list_rows);
    render_list(st, spin, list, buf, theme, mode);
    if body > list_rows {
        let y = list.bottom();
        let label = st.selected.clone().unwrap_or_default();
        rail::divider(Rect::new(area.x, y, area.width, 1), &label, buf, theme);
        let detail = Rect::new(inner.x, y + 1, inner.width, area.bottom().saturating_sub(y + 1));
        rail::render_detail(st, spin, detail, buf, theme, mode);
    }
}

/// One row per root (lead), scrolled by `tree_scroll`.
fn render_list(st: &mut State, spin: &'static str, rect: Rect, buf: &mut Buffer, theme: &Theme, mode: IconMode) {
    st.hit(rect, Target::Tree);
    let height = usize::from(rect.height);
    let scroll = st.tree_scroll.min(st.runs.len().saturating_sub(height));
    st.tree_scroll = scroll;
    if st.runs.is_empty() {
        rail::put(buf, rect, 0, &Line::styled(rail::EMPTY, theme.fg(Token::Dim)));
    }
    let mut hits = Vec::new();
    for (node, y) in st.runs.iter().skip(scroll).take(height).zip(rect.y..) {
        let line = Rect::new(rect.x, y, rect.width, 1);
        if st.selected.as_deref() == Some(node.id.as_str()) {
            buf.set_style(line, theme.bg(Token::SelectedBg));
        }
        row(st, spin, node, y, rect, &mut hits, buf, theme, mode);
    }
    for (r, t) in hits {
        st.hit(r, t);
    }
}

/// One lead's row: `▾ state role label  strip  done/total elapsed`. The strip is cut to `+N` when it does not fit.
#[expect(
    clippy::too_many_arguments,
    reason = "drawing helper: the row's state, place and sinks"
)]
#[expect(
    clippy::too_many_lines,
    reason = "drawing helper: the whole row in one place, in the order it is drawn"
)]
fn row(
    st: &State,
    spin: &'static str,
    node: &RunNode,
    y: u16,
    rect: Rect,
    hits: &mut Vec<(Rect, Target)>,
    buf: &mut Buffer,
    theme: &Theme,
    mode: IconMode,
) {
    let selected = st.selected.as_deref() == Some(node.id.as_str());
    let effect = st.effect(&node.id);
    let offset = match effect {
        Some((Effect::FadeIn, 0)) => 2,
        Some((Effect::FadeIn, 1)) => 1,
        _ => 0,
    };
    let end = rect.right();
    let mut x = rect.x + offset;
    let collapsed = st.collapsed.contains(&node.id);
    let has_children = !node.children.is_empty();
    let chevron = match (has_children, collapsed) {
        (false, _) => " ",
        (true, false) => "▾",
        (true, true) => "▸",
    };
    let toggle_x = x;
    let guide = rail::part_style(Part::Guide, node.status, effect, selected, theme);
    write(buf, &mut x, end, y, chevron, guide);
    if has_children {
        hits.push((Rect::new(toggle_x, y, 1, 1), Target::Toggle(node.id.clone())));
    }
    let icon = if node.status == RunStatus::Running {
        spin
    } else {
        state_glyph(state_kind(node.status), mode)
    };
    write(buf, &mut x, end, y, " ", theme.fg(Token::Dim));
    write(
        buf,
        &mut x,
        end,
        y,
        icon,
        rail::part_style(Part::Icon, node.status, effect, selected, theme),
    );
    write(
        buf,
        &mut x,
        end,
        y,
        &format!(" {}", role_glyph(role_of(node), node.parent.is_some(), mode)),
        rail::part_style(Part::Role, node.status, effect, selected, theme),
    );

    let done = node.children.iter().filter(|w| w.status == RunStatus::Done).count();
    // A lead without workers shows no count, only its elapsed.
    let count = if has_children {
        format!("{done}/{} ", node.children.len())
    } else {
        String::new()
    };
    let right = format!("{count}{:>5}", fmt_elapsed(st.elapsed_ms(node)));
    // The right side is dropped when the label leaves no room for it, else it keeps one gap column before the strip.
    let right_x = end.saturating_sub(u16::try_from(right.len()).unwrap_or(u16::MAX));
    let fits = right_x >= x.saturating_add(4);
    let strip_end = if fits { right_x - 1 } else { end };
    // The label yields to the strip: it takes what is left of the row once [`STRIP_ROOM`] and the hidden-child count
    // are set aside.
    let hidden_count = if collapsed && has_children {
        format!(" +{}", node.children.len())
    } else {
        String::new()
    };
    let hidden_width = u16::try_from(hidden_count.len()).unwrap_or(u16::MAX);
    let label_room = usize::from(
        strip_end
            .saturating_sub(x)
            .saturating_sub(1 + STRIP_ROOM + hidden_width),
    );
    let mut name = format!(" {}", row_label(node, label_room));
    name.push_str(&hidden_count);
    write(
        buf,
        &mut x,
        end,
        y,
        &name,
        rail::part_style(Part::Name, node.status, effect, selected, theme),
    );

    let room = usize::from(strip_end.saturating_sub(x.saturating_add(1)));
    let strip = if collapsed { &[][..] } else { &node.children[..] };
    let (shown, hidden) = fit(strip.len(), room);
    x = x.saturating_add(1);
    for w in &strip[..shown] {
        let cell_selected = st.selected.as_deref() == Some(w.id.as_str());
        let mut style = rail::part_style(Part::Icon, w.status, st.effect(&w.id), cell_selected, theme);
        if cell_selected {
            style = style.add_modifier(Modifier::BOLD);
        }
        let cell = x;
        write(buf, &mut x, end, y, glyph(w.status, spin, mode), style);
        hits.push((Rect::new(cell, y, 1, 1), Target::Select(w.id.clone())));
    }
    if let Some(n) = hidden {
        write(buf, &mut x, end, y, &format!("+{n}"), theme.fg(Token::Dim));
    }
    if fits {
        let mut at = right_x;
        write(buf, &mut at, end, y, &right, theme.fg(Token::Dim));
    }

    // Pushed after the cells: a click on a cell selects the worker, anywhere else on the row the lead.
    hits.push((Rect::new(rect.x, y, rect.width, 1), Target::Select(node.id.clone())));
}

/// The strip glyph of a worker: the spinner while running, else the state glyph of its status (the same set the
/// tree rows use, so no two states look alike).
fn glyph(status: RunStatus, spin: &'static str, mode: IconMode) -> &'static str {
    if status == RunStatus::Running {
        spin
    } else {
        state_glyph(state_kind(status), mode)
    }
}

/// How many of `n` cells fit in `room` columns, and how many are hidden behind a `+N` tail (none when all fit).
fn fit(n: usize, room: usize) -> (usize, Option<usize>) {
    if n <= room {
        return (n, None);
    }
    (0..room)
        .rev()
        .find_map(|k| {
            let hidden = n - k;
            (k + format!("+{hidden}").len() <= room).then_some((k, Some(hidden)))
        })
        .unwrap_or((0, None))
}

/// Writes `text` at `*x` (clipped to `end`) and moves `*x` past it.
fn write(buf: &mut Buffer, x: &mut u16, end: u16, y: u16, text: &str, style: impl Into<Style>) {
    if *x < end {
        let (next, _) = buf.set_stringn(*x, y, text, usize::from(end - *x), style);
        *x = next;
    }
}
