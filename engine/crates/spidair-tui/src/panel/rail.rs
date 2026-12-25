//! Design A, the rail: a column on the right with a divider line on its left. A header with the Manager root and
//! the counts, the run tree (leads, their workers) with collapse toggles, a divider, and the selected run's task
//! and recent activity.

use std::fmt::Write as _;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use spidair_subagents::{RunNode, RunStatus};
use unicode_width::UnicodeWidthStr;

use super::nav::follow;
use super::{
    Effect, Role, Row, State, StateKind, Target, fmt_elapsed, fmt_tokens, role_glyph, role_of, row_label, run_label,
    separator_at, state_glyph, state_kind, status_word,
};
use crate::prompt_frame::icons::IconMode;
use crate::theme::{Theme, Token};

/// Narrowest rail.
const MIN_WIDTH: u16 = 24;
/// Share of the body the tree gets (Node rail `treeSplitPct`).
pub(super) const TREE_PCT: u16 = 45;
/// Lines of the task shown in the detail pane.
const TASK_LINES: usize = 3;

/// Columns a tree row keeps for its label before it drops the elapsed/token meta instead of cutting the label
/// shorter: enough for `lead · ` and a word of task, so at 30 columns the row still says what the run is doing and
/// the time is left to the detail pane.
const MIN_LABEL: usize = 14;

/// The tree's line while there is no run at all. It names what produces one: for a session's first frame an Agents tab
/// saying "nothing here" says nothing about how anything ever gets here (the browser tab's `Type a URL above (F6) to
/// open the browser.` is the pattern).
pub(super) const EMPTY: &str = "no subagents yet · a run appears here when the agent spawns one";

/// Columns of the rail on a `total` columns wide screen, `width_pct` percent of it.
pub(super) fn width(total: u16, width_pct: u16) -> u16 {
    let w = u16::try_from(u32::from(total) * u32::from(width_pct) / 100).unwrap_or(total);
    w.max(MIN_WIDTH).min(total)
}

/// Draws the rail into `area` and registers its mouse targets.
pub(super) fn render(st: &mut State, area: Rect, buf: &mut Buffer, theme: &Theme, mode: IconMode) {
    if !frame(area, buf, theme) {
        return;
    }
    let inner = Rect::new(area.x + 2, area.y, area.width - 3, area.height);
    let spin = st.spinner();
    put(buf, inner, 0, &header(st, spin, theme, inner.width, mode));
    let body = area.height - 1;
    let tree_rows = if body < 8 {
        body
    } else {
        (body * TREE_PCT / 100).clamp(3, body - 4)
    };
    let tree = Rect::new(inner.x, inner.y + 1, inner.width, tree_rows);
    render_tree(st, spin, tree, buf, theme, mode);
    if body > tree_rows {
        let y = tree.bottom();
        let label = st.selected.clone().unwrap_or_default();
        divider(Rect::new(area.x, y, area.width, 1), &label, buf, theme);
        let detail = Rect::new(inner.x, y + 1, inner.width, area.bottom().saturating_sub(y + 1));
        render_detail(st, spin, detail, buf, theme, mode);
    }
}

/// Draws the Agents tab body into `area`: the run tree, full height, with no header row and no left border (the tab
/// draws its own header). Registers the same mouse targets as [`render`]; the selected run's activity is not drawn here.
pub(super) fn render_body(st: &mut State, area: Rect, buf: &mut Buffer, theme: &Theme, mode: IconMode) {
    clear(area, buf);
    if area.width < 8 || area.height == 0 {
        return;
    }
    let spin = st.spinner();
    render_tree(st, spin, area, buf, theme, mode);
}

/// Clears `area` and draws the frame both side panels share: the left border line down it. Returns false when `area`
/// is too small for a panel, after the clear only.
pub(super) fn frame(area: Rect, buf: &mut Buffer, theme: &Theme) -> bool {
    clear(area, buf);
    if area.width < 8 || area.height < 3 {
        return false;
    }
    let border = theme.fg(Token::BorderMuted);
    for y in area.top()..area.bottom() {
        buf.set_string(area.x, y, "│", border);
    }
    true
}

pub(super) fn clear(area: Rect, buf: &mut Buffer) {
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            buf[(x, y)].reset();
        }
    }
}

/// Writes `line` on row `row` of `rect`, clipped to its width.
pub(super) fn put(buf: &mut Buffer, rect: Rect, row: u16, line: &Line<'_>) {
    if row < rect.height {
        buf.set_line(rect.x, rect.y + row, line, rect.width);
    }
}

/// `Manager` with the spinner while anything runs; right: running/total, failures, the mode badge.
pub(super) fn header(st: &State, spin: &'static str, theme: &Theme, width: u16, mode: IconMode) -> Line<'static> {
    let (mut total, mut running, mut failed) = (0, 0, 0);
    super::walk(&st.runs, &mut |n| {
        total += 1;
        running += usize::from(n.status == RunStatus::Running);
        failed += usize::from(n.status == RunStatus::Failed);
    });
    let leads = st.runs.iter().any(|n| !n.children.is_empty());
    let icon = if running > 0 {
        Span::styled(spin, theme.fg(Token::Accent))
    } else {
        // The header is the manager's own row: its role glyph stands where the idle state glyph would.
        Span::styled(role_glyph(Role::Manager, false, mode), theme.fg(Token::Dim))
    };
    let left = vec![
        icon,
        Span::styled(" Manager", theme.fg(Token::Accent).add_modifier(Modifier::BOLD)),
    ];
    let count = if running > 0 { Token::Success } else { Token::Dim };
    let mut right = vec![
        Span::styled(format!("{running}/{total}"), theme.fg(count)),
        Span::styled(" running", theme.fg(Token::Dim)),
    ];
    if failed > 0 {
        right.push(Span::styled(
            format!("  {} {failed}", state_glyph(StateKind::Failed, mode)),
            theme.fg(Token::Error),
        ));
    }
    let badge = if leads { "  LEADS" } else { "  SIMPLE" };
    right.push(Span::styled(badge, theme.fg(Token::Muted).add_modifier(Modifier::BOLD)));
    justify(left, right, width)
}

/// `left` then `right` flush right; `left` is cut (with `…`) to make room.
fn justify(left: Vec<Span<'static>>, right: Vec<Span<'static>>, width: u16) -> Line<'static> {
    let width = usize::from(width);
    let rw: usize = right.iter().map(|s| s.content.width()).sum();
    let mut spans = truncate(left, width.saturating_sub(rw + 1));
    let lw: usize = spans.iter().map(|s| s.content.width()).sum();
    if lw + rw <= width {
        spans.push(Span::raw(" ".repeat(width - lw - rw)));
        spans.extend(right);
    }
    Line::from(spans)
}

/// The spans cut to `width` columns, the last visible char replaced by `…` when cut.
pub(super) fn truncate(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let total: usize = spans.iter().map(|s| s.content.width()).sum();
    if total <= width {
        return spans;
    }
    let mut out = Vec::new();
    let mut left = width.saturating_sub(1);
    for span in spans {
        let w = span.content.width();
        if w <= left {
            left -= w;
            out.push(span);
            continue;
        }
        let cut = cut_to(&span.content, left);
        out.push(Span::styled(format!("{cut}…"), span.style));
        break;
    }
    out
}

/// The longest prefix of `s` at most `width` columns wide.
pub(super) fn cut_to(s: &str, width: usize) -> &str {
    crate::text::prefix_within(s, width)
}

/// The parts of a tree row, styled separately.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Part {
    /// The indent and the collapse toggle.
    Guide,
    /// The state glyph (the spinner while running).
    Icon,
    /// The role glyph.
    Role,
    /// The run's label: what it is doing.
    Name,
    /// The elapsed time and the token count, flush right.
    Meta,
}

pub(super) fn render_tree(
    st: &mut State,
    spin: &'static str,
    rect: Rect,
    buf: &mut Buffer,
    theme: &Theme,
    mode: IconMode,
) {
    st.hit(rect, Target::Tree);
    let moved = std::mem::take(&mut st.follow);
    let rows = st.rows();
    let lines = tree_lines(&rows);
    let height = usize::from(rect.height);
    let mut scroll = st.tree_scroll;
    if moved
        && let Some(at) = lines
            .iter()
            .position(|l| l.is_some_and(|r| st.selected.as_deref() == Some(r.node.id.as_str())))
    {
        scroll = follow(scroll, at, height);
    }
    let scroll = scroll.min(lines.len().saturating_sub(height));
    if rows.is_empty() {
        // Cut with the column's ellipsis, as every other line that can be too long for its column is.
        let hint = Line::styled(EMPTY, theme.fg(Token::Dim));
        let cut = crate::text::truncate(&hint, usize::from(rect.width), "…");
        buf.set_line(rect.x, rect.y, &cut, rect.width);
    }
    let mut targets = Vec::new();
    for (entry, y) in lines.iter().skip(scroll).take(height).zip(rect.y..) {
        let Some(row) = entry else {
            separator(Rect::new(rect.x, y, rect.width, 1), buf, theme);
            continue;
        };
        let (line, offset, toggle) = tree_row(st, row, spin, theme, rect.width, mode);
        let line_rect = Rect::new(rect.x, y, rect.width, 1);
        if st.selected.as_deref() == Some(row.node.id.as_str()) {
            buf.set_style(line_rect, theme.bg(Token::SelectedBg));
        }
        let x = rect.x + offset;
        buf.set_line(x, y, &line, rect.width.saturating_sub(offset));
        let id = row.node.id.clone();
        if let Some(col) = toggle {
            targets.push((Rect::new(x + col, y, 1, 1), Target::Toggle(id.clone())));
        }
        targets.push((line_rect, Target::Select(id)));
    }
    st.tree_scroll = scroll;
    for (r, t) in targets {
        st.hit(r, t);
    }
}

/// The tree's lines: one per row, and a `None` for the separator that comes before the first finished run.
fn tree_lines<'r, 'a>(rows: &'r [Row<'a>]) -> Vec<Option<&'r Row<'a>>> {
    let split = separator_at(rows);
    let mut lines = Vec::with_capacity(rows.len() + 1);
    for (i, row) in rows.iter().enumerate() {
        if Some(i) == split {
            lines.push(None);
        }
        lines.push(Some(row));
    }
    lines
}

/// One tree row: the line, its slide-in offset, and the column of its collapse toggle.
///
/// The row reads `guide state role label`: the guide is the indent and the collapse toggle, the state glyph says
/// what the run is doing, the role glyph says who it is (a lead, a worker, a manager, a nested child), and the label
/// is the run's task in [`row_label`]'s words — never the agent's name. At 30 columns the row keeps the guide, the
/// state and the role glyph, the label is cut, and the elapsed/token meta gives way to it.
fn tree_row(
    st: &State,
    row: &Row<'_>,
    spin: &'static str,
    theme: &Theme,
    width: u16,
    mode: IconMode,
) -> (Line<'static>, u16, Option<u16>) {
    let n = row.node;
    let has_children = row.kids > 0;
    let mut guide: String = if row.flat {
        // A finished run is listed flat under the separator: the indent of a guide, with no connector and no toggle.
        "  ".to_owned()
    } else {
        let mut guide: String = row.guides.iter().map(|&g| if g { "│ " } else { "  " }).collect();
        guide.push_str(if row.last { "└─" } else { "├─" });
        guide
    };
    let toggle_col = has_children.then(|| u16::try_from(guide.width()).unwrap_or(0));
    guide.push(match (has_children, row.collapsed) {
        _ if row.flat => ' ',
        (false, _) => '─',
        (true, false) => '▾',
        (true, true) => '▸',
    });
    guide.push(' ');
    let icon = if n.status == RunStatus::Running {
        spin
    } else {
        state_glyph(state_kind(n.status), mode)
    };
    let role = role_glyph(role_of(n), !row.guides.is_empty(), mode);
    // A collapsed lead keeps its hidden-child count, so the label is cut to leave room for it.
    let hidden = if row.collapsed && has_children {
        format!(" +{}", row.kids)
    } else {
        String::new()
    };
    let meta = format!(
        " {:>5} {:>5}{}",
        fmt_elapsed(st.elapsed_ms(n)),
        fmt_tokens(n.tokens),
        allocation_column(n)
    );
    let effect = st.effect(&n.id);
    let selected = st.selected.as_deref() == Some(n.id.as_str());
    let style = |part| part_style(part, n.status, effect, selected, theme);
    let spans = |parts: &[(Part, String)]| -> Vec<Span<'static>> {
        parts.iter().map(|(p, s)| Span::styled(s.clone(), style(*p))).collect()
    };
    let offset = match effect {
        Some((Effect::FadeIn, 0)) => 2,
        Some((Effect::FadeIn, 1)) => 1,
        _ => 0,
    };
    // The label is what the row is doing, so it takes the room the fixed parts leave and is cut there: the guide, the
    // state and the role glyphs always stay, and so does the hidden-child count. The meta is dropped before the label
    // is cut to a stub — a narrow row says what the run is doing, not how long it has been at it.
    let fixed = guide.width() + icon.width() + role.width() + 2; // the two spaces before the role and the label
    let free = usize::from(width.saturating_sub(offset)).saturating_sub(1 + fixed + hidden.width());
    let label_room = free.saturating_sub(meta.width());
    let right: Vec<(Part, String)> = if label_room >= MIN_LABEL {
        vec![(Part::Meta, meta)]
    } else {
        Vec::new()
    };
    let label_room = if right.is_empty() { free } else { label_room };
    let label = format!(" {}{hidden}", row_label(n, label_room));
    let left = [
        (Part::Guide, guide),
        (Part::Icon, icon.to_owned()),
        (Part::Role, format!(" {role}")),
        (Part::Name, label),
    ];
    let line = justify(spans(&left), spans(&right), width.saturating_sub(offset));
    (line, offset, toggle_col)
}

/// The style of a row part for the node's status, its running transition and the selection.
pub(super) fn part_style(
    part: Part,
    status: RunStatus,
    effect: Option<(Effect, usize)>,
    selected: bool,
    theme: &Theme,
) -> Style {
    let bold = |s: Style| s.add_modifier(Modifier::BOLD);
    match (effect, part) {
        (Some((Effect::FadeIn, 0)), _) => return theme.fg(Token::Dim),
        (Some((Effect::FadeIn, _)), _) => return theme.fg(Token::Muted),
        (Some((Effect::Settle, 0)), Part::Icon) => return bold(theme.fg(Token::Accent)),
        (Some((Effect::Settle, _)), Part::Icon) => return bold(theme.fg(Token::Success)),
        (Some((Effect::Settle, _)), Part::Name) => return bold(theme.fg(Token::Text)),
        (Some((Effect::Flash, 0)), Part::Icon | Part::Name) => {
            return bold(theme.fg(Token::Error)).add_modifier(Modifier::REVERSED);
        }
        (Some((Effect::Flash, _)), Part::Icon | Part::Name) => return bold(theme.fg(Token::Error)),
        _ => {}
    }
    let base = match part {
        Part::Guide => theme.fg(Token::BorderMuted),
        Part::Icon => theme.fg(icon_token(status)),
        // The role glyph carries the run's identity: muted under a live row, dim once it is done, quiet when stopped.
        Part::Role => match status {
            RunStatus::Done | RunStatus::Stopped | RunStatus::Interrupted => theme.fg(Token::Dim),
            _ => theme.fg(Token::Muted),
        },
        Part::Name => match status {
            RunStatus::Failed => theme.fg(Token::Error),
            RunStatus::Running | RunStatus::Waiting => theme.fg(Token::Text),
            RunStatus::Done => theme.fg(Token::Dim),
            _ => theme.fg(Token::Muted),
        },
        Part::Meta => theme.fg(Token::Dim),
    };
    if selected && part == Part::Name {
        bold(base)
    } else {
        base
    }
}

fn icon_token(status: RunStatus) -> Token {
    // Done is quiet: its glyph recedes like a queued or a stopped one, instead of flashing a success colour (and it
    // is never a tick).
    match status {
        RunStatus::Running => Token::Accent,
        RunStatus::Failed => Token::Error,
        RunStatus::Waiting | RunStatus::Interrupted => Token::Warning,
        RunStatus::Done | RunStatus::Queued | RunStatus::Stopped => Token::Dim,
    }
}

/// `├──── label ──` across the rail, joining the border line.
pub(super) fn divider(rect: Rect, label: &str, buf: &mut Buffer, theme: &Theme) {
    let style = theme.fg(Token::BorderMuted);
    let width = usize::from(rect.width);
    let line = format!("├─{}", "─".repeat(width.saturating_sub(2)));
    buf.set_stringn(rect.x, rect.y, line, width, style);
    if !label.is_empty() && width > 8 {
        let label = format!(" {} ", cut_to(label, width - 6));
        buf.set_string(rect.x + 3, rect.y, label, theme.fg(Token::Dim));
    }
}

/// The line that splits the running runs from the finished ones in the tree: `── finished ──`, across the tree's width
/// in the divider's colour. The tree has no border column to join, so it starts with a plain dash.
pub(super) fn separator(rect: Rect, buf: &mut Buffer, theme: &Theme) {
    let style = theme.fg(Token::BorderMuted);
    let width = usize::from(rect.width);
    let label = " finished ";
    let line = format!("──{label}{}", "─".repeat(width.saturating_sub(2 + label.width())));
    buf.set_stringn(rect.x, rect.y, line, width, style);
}

pub(super) fn render_detail(
    st: &mut State,
    spin: &'static str,
    rect: Rect,
    buf: &mut Buffer,
    theme: &Theme,
    mode: IconMode,
) {
    st.hit(rect, Target::Log);
    let Some(n) = st.selected_node() else {
        let hint = Line::styled("click a run to see its activity", theme.fg(Token::Dim));
        put(buf, rect, 0, &hint);
        return;
    };
    let id = n.id.clone();
    let width = usize::from(rect.width);
    let mut lines = detail_head(st, n, spin, theme, rect.width, mode);
    let task = wrap(&n.task, width);
    let cut = task.len() > TASK_LINES;
    for (i, l) in task.into_iter().take(TASK_LINES).enumerate() {
        let l = if cut && i + 1 == TASK_LINES {
            format!("{}…", cut_to(&l, width - 1))
        } else {
            l
        };
        lines.push(Line::styled(l, theme.fg(Token::Muted)));
    }
    if let Some(q) = &n.question {
        for l in wrap(&format!("? {q}"), width) {
            lines.push(Line::styled(l, theme.fg(Token::Warning)));
        }
    }
    lines.push(Line::default());
    write_with_activity(st, &id, lines, rect, buf, theme);
}

/// Writes `lines` (the head of run `id`) into `rect`, then as much of its recent activity as fits below them. The
/// view is `st.log_back` lines back from the newest (clamped to the history and stored back); the newest line is
/// marked.
pub(super) fn write_with_activity(
    st: &mut State,
    id: &str,
    mut lines: Vec<Line<'static>>,
    rect: Rect,
    buf: &mut Buffer,
    theme: &Theme,
) {
    let room = usize::from(rect.height).saturating_sub(lines.len());
    let history: Vec<&String> = st.history.get(id).map(|h| h.iter().collect()).unwrap_or_default();
    let back = st.log_back.min(history.len().saturating_sub(room));
    let end = history.len() - back;
    let shown = &history[end.saturating_sub(room)..end];
    for (i, entry) in shown.iter().enumerate() {
        let newest = back == 0 && i + 1 == shown.len();
        lines.push(activity_line(entry, newest, theme, rect.width));
    }
    st.log_back = back;
    for (line, row) in lines.iter().zip(0..rect.height) {
        put(buf, rect, row, line);
    }
}

/// The run's spend against its allocation for each axis it has: ` 3.0k/5.0k` tokens, ` $0.12/$0.50` dollars. Empty for a run
/// with no allocation. The spend is the run's own and its subtree's.
fn allocation_column(n: &RunNode) -> String {
    let Some(allocation) = n.allocation else {
        return String::new();
    };
    let mut column = String::new();
    if let Some(max) = allocation.max_tokens {
        let spent = match n.spent_tokens() {
            0 => "0".to_owned(),
            tokens => fmt_tokens(tokens),
        };
        let _ = write!(column, " {spent}/{}", fmt_tokens(max));
    }
    if let Some(max) = allocation.max_cost_usd {
        let _ = write!(column, " ${:.2}/${max:.2}", n.spent_cost());
    }
    column
}

/// State glyph, role glyph and the run's label, the status word on the right; then id, elapsed, tokens, turns and
/// tool calls.
pub(super) fn detail_head(
    st: &State,
    n: &RunNode,
    spin: &'static str,
    theme: &Theme,
    width: u16,
    mode: IconMode,
) -> Vec<Line<'static>> {
    let icon = if n.status == RunStatus::Running {
        spin
    } else {
        state_glyph(state_kind(n.status), mode)
    };
    let role = role_glyph(role_of(n), n.parent.is_some(), mode);
    let left = vec![
        Span::styled(icon, theme.fg(icon_token(n.status))),
        Span::styled(format!(" {role}"), theme.fg(Token::Muted)),
        Span::styled(
            format!(" {}", run_label(n)),
            theme.fg(Token::Accent).add_modifier(Modifier::BOLD),
        ),
    ];
    let right = vec![Span::styled(status_word(n.status), theme.fg(icon_token(n.status)))];
    let mut meta = format!("{} · {}", n.id, fmt_elapsed(st.elapsed_ms(n)));
    if n.tokens > 0 {
        let _ = write!(meta, " · {} tok", fmt_tokens(n.tokens));
    }
    let _ = write!(meta, " · {}t · {} tools", n.turns, n.tool_calls);
    let meta = truncate(vec![Span::styled(meta, theme.fg(Token::Dim))], usize::from(width));
    vec![justify(left, right, width), Line::from(meta)]
}

/// One history entry: `› verb rest` for the newest, muted for older ones; final status lines in their color.
pub(super) fn activity_line(entry: &str, newest: bool, theme: &Theme, width: u16) -> Line<'static> {
    let (verb, rest) = entry.split_once(' ').unwrap_or((entry, ""));
    // The panel writes its final-status lines with the unicode glyph set (see `status_icon`). A finished run is quiet
    // here too: its line is muted, not green.
    let (lead, verb_style, rest_style) = if verb == state_glyph(StateKind::Done, IconMode::Unicode) {
        ("  ", theme.fg(Token::Muted), theme.fg(Token::Muted))
    } else if verb == state_glyph(StateKind::Failed, IconMode::Unicode) {
        ("  ", theme.fg(Token::Error), theme.fg(Token::Error))
    } else if newest {
        (
            "› ",
            theme.fg(Token::Text).add_modifier(Modifier::BOLD),
            theme.fg(Token::Text),
        )
    } else {
        ("  ", theme.fg(Token::Muted), theme.fg(Token::Dim))
    };
    let spans = vec![
        Span::styled(lead, theme.fg(Token::Accent)),
        Span::styled(verb.to_owned(), verb_style),
        Span::styled(format!(" {rest}"), rest_style),
    ];
    Line::from(truncate(spans, usize::from(width)))
}

/// `text` word-wrapped to `width` columns; words longer than a line are cut.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let need = if line.is_empty() {
            word.width()
        } else {
            line.width() + 1 + word.width()
        };
        if need > width && !line.is_empty() {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(cut_to(word, width));
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_and_truncate() {
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("abcdefghij", 4), ["abcd"]);
        let cut = truncate(vec![Span::raw("hello"), Span::raw(" world")], 8);
        let text: String = cut.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "hello w…");
        assert_eq!(width(160, 28), 44);
        assert_eq!(width(160, 20), 32);
        assert_eq!(width(50, 28), 24);
        assert_eq!(width(10, 28), 10);
    }
}

#[cfg(test)]
mod hostile {
    use proptest::prelude::*;
    use spidair_testkit::hostile::{cases, hostile_text};
    use unicode_width::UnicodeWidthStr;

    use super::*;

    proptest! {
        #![proptest_config(cases())]

        /// A rail row cut to a width fits it, for any text: the cut and the spans cut alike.
        #[test]
        fn rail_cuts_fit_the_width(text in hostile_text(), width in 0usize..60) {
            prop_assert!(UnicodeWidthStr::width(cut_to(&text, width)) <= width);
            let spans = vec![Span::raw(text.clone()), Span::raw(text)];
            let cut: usize = truncate(spans, width).iter().map(|s| UnicodeWidthStr::width(s.content.as_ref())).sum();
            prop_assert!(cut <= width);
        }

    }
}
