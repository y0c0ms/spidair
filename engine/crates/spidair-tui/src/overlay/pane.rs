//! Two-pane selector: groups on the left, the rows of the highlighted group on the right (Node's `pane.ts`, which
//! `panels.ts` uses for `/model` and `/login`). Pure state, key handling and rendering; the overlay frame
//! ([`super::draw`]) adds the title and hint lines and the outer border.
//!
//! The state is generic over the row's value `T`. [`handle_key`] returns the new state plus an optional
//! [`PaneAction`] (a select, a favourite toggle, a subagent-capability toggle, a reload, or a cancel). Keys are read
//! from crossterm events; printable keys (any non-control character) extend the filter.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// The smallest total width of the boxed layout, borders included (Node's `MIN_PANE_COLS`). Narrower bodies are drawn
/// at this width minus the two border cells.
pub const MIN_PANE_COLS: usize = 40;

/// The left column's cap and floor (`min(30, max(14, 40%))`).
const LEFT_MAX: usize = 30;
const LEFT_MIN: usize = 14;

/// Which pane the cursor is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pane {
    /// The group list.
    #[default]
    Left,
    /// The rows of the highlighted group.
    Right,
}

/// One selectable row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row<T> {
    /// The name, shown after the cursor, mark and star.
    pub label: String,
    /// Text after the label, used when `columns` is `None`.
    pub detail: String,
    /// Aligned cells after the label; the right pane sizes each column to its widest cell.
    pub columns: Option<Vec<String>>,
    /// Shown under the list while this row is highlighted.
    pub footer: Option<String>,
    /// Starred: a `★` before the label.
    pub favorite: bool,
    /// One cell before the label: `●` for the current or signed-in item, `" "` otherwise.
    pub mark: String,
    /// Drawn in the muted colour while the cursor is elsewhere (the `/model` panel dims a model that cannot run a
    /// subagent). The highlighted row keeps the accent colour, so the cursor is never hard to find.
    pub dim: bool,
    /// Lower-cased text the filter matches against.
    pub search: String,
    /// What the row stands for; handed back in the actions.
    pub value: T,
}

/// A named group of rows, shown in the left pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group<T> {
    /// The name in the left pane.
    pub label: String,
    /// One cell before the label.
    pub mark: String,
    /// The rows of the group.
    pub rows: Vec<Row<T>>,
    /// Lines shown under the rows of the right pane (alone when the group has no rows).
    pub help: Vec<String>,
}

/// The whole selector state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneState<T> {
    /// Every group, unfiltered.
    pub groups: Vec<Group<T>>,
    /// The filter typed so far.
    pub filter: String,
    /// The pane the cursor is in.
    pub pane: Pane,
    /// Index into the visible groups.
    pub group: usize,
    /// Index into the visible rows of the highlighted group.
    pub row: usize,
    /// The column header of the right pane: the label's heading, then one heading per column. Empty for no header.
    pub header: Vec<String>,
}

impl<T> PaneState<T> {
    /// A state with the cursor on the first group, in the left pane.
    pub fn new(groups: Vec<Group<T>>, filter: impl Into<String>) -> Self {
        Self {
            groups,
            filter: filter.into(),
            pane: Pane::Left,
            group: 0,
            row: 0,
            header: Vec::new(),
        }
    }
}

/// What a key asks the panel to do. The state already holds the cursor move or filter edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneAction<T> {
    /// Enter on a row: the panel picks it.
    Select {
        /// The group the row is in.
        group: Group<T>,
        /// The row.
        row: Row<T>,
    },
    /// Alt+S: toggles the row's favourite. The panel stays open; the caller rebuilds the groups.
    Favorite {
        /// The group the row is in.
        group: Group<T>,
        /// The row.
        row: Row<T>,
    },
    /// Ctrl+D (or Alt+D, for terminals that eat Ctrl+D): flips the row's subagent capability. The panel stays open.
    SubagentToggle {
        /// The group the row is in.
        group: Group<T>,
        /// The row.
        row: Row<T>,
    },
    /// Ctrl+R: the caller refreshes the list. The panel stays open.
    Reload,
    /// Ctrl+A: the caller adds an entry of its own kind (the model panel: connect a provider). Panels without one
    /// ignore it.
    Add,
    /// Esc: the panel closes.
    Cancel,
}

/// The result of one key: the new state and the action, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneStep<T> {
    /// The state after the key.
    pub state: PaneState<T>,
    /// What the key asks for, if anything.
    pub action: Option<PaneAction<T>>,
}

/// A group as it is shown: its rows after the filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibleGroup<'a, T> {
    /// The group.
    pub group: &'a Group<T>,
    /// Its rows that match the filter (all of them when the label matches).
    pub rows: Vec<&'a Row<T>>,
}

/// The highlighted group and row; `None` when the visible list is empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Highlighted<'a, T> {
    /// The highlighted visible group.
    pub group: Option<VisibleGroup<'a, T>>,
    /// The highlighted row.
    pub row: Option<&'a Row<T>>,
}

/// A group shows when its label matches the filter or one of its rows does. When the label matches, every row shows.
pub fn visible_groups<T>(state: &PaneState<T>) -> Vec<VisibleGroup<'_, T>> {
    let filter = state.filter.trim().to_lowercase();
    state
        .groups
        .iter()
        .filter_map(|group| {
            let label_match = filter.is_empty() || group.label.to_lowercase().contains(&filter);
            let rows: Vec<&Row<T>> = if label_match {
                group.rows.iter().collect()
            } else {
                group
                    .rows
                    .iter()
                    .filter(|row| row.search.to_lowercase().contains(&filter))
                    .collect()
            };
            (label_match || !rows.is_empty()).then_some(VisibleGroup { group, rows })
        })
        .collect()
}

/// The highlighted group and row (the cursor clamped to the visible lists).
pub fn highlighted<T>(state: &PaneState<T>) -> Highlighted<'_, T> {
    let groups = visible_groups(state);
    let index = clamp(state.group.cast_signed(), groups.len());
    let group = groups.into_iter().nth(index);
    let row = group
        .as_ref()
        .and_then(|g| g.rows.get(clamp(state.row.cast_signed(), g.rows.len())).copied());
    Highlighted { group, row }
}

/// `index` clamped to `0..len`; 0 for an empty list.
fn clamp(index: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let last = isize::try_from(len - 1).unwrap_or(isize::MAX);
    usize::try_from(index.clamp(0, last)).unwrap_or(0)
}

/// The keys the pane reads, from a crossterm key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Esc,
    Up,
    Down,
    Left,
    Right,
    Enter,
    AltS,
    AltD,
    CtrlD,
    CtrlR,
    CtrlA,
    Backspace,
    Char(char),
    Other,
}

fn classify(key: KeyEvent) -> Key {
    let mods = key.modifiers;
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    let alt = mods.contains(KeyModifiers::ALT);
    let plain = !ctrl && !alt;
    match key.code {
        KeyCode::Esc => Key::Esc,
        KeyCode::Up if plain => Key::Up,
        KeyCode::Down if plain => Key::Down,
        KeyCode::Left if plain => Key::Left,
        KeyCode::Right if plain => Key::Right,
        KeyCode::Enter if plain => Key::Enter,
        KeyCode::Backspace if plain => Key::Backspace,
        KeyCode::Char(c) if alt && !ctrl && c.eq_ignore_ascii_case(&'s') => Key::AltS,
        // Alt+D is the same toggle as Ctrl+D: some terminals take Ctrl+D for themselves (end of input).
        KeyCode::Char(c) if alt && !ctrl && c.eq_ignore_ascii_case(&'d') => Key::AltD,
        KeyCode::Char(c) if ctrl && !alt && c.eq_ignore_ascii_case(&'d') => Key::CtrlD,
        KeyCode::Char(c) if ctrl && !alt && c.eq_ignore_ascii_case(&'r') => Key::CtrlR,
        KeyCode::Char(c) if ctrl && !alt && c.eq_ignore_ascii_case(&'a') => Key::CtrlA,
        KeyCode::Char(c) if plain && !c.is_control() => Key::Char(c),
        _ => Key::Other,
    }
}

/// The highlighted group and row, owned, for an action.
fn pair<T: Clone>(state: &PaneState<T>) -> Option<(Group<T>, Row<T>)> {
    let current = highlighted(state);
    let group = current.group?.group.clone();
    let row = current.row?.clone();
    Some((group, row))
}

/// One key press. Returns the new state, plus an action when the panel should do something beyond moving.
pub fn handle_key<T: Clone>(mut state: PaneState<T>, key: KeyEvent) -> PaneStep<T> {
    let key = classify(key);
    let action = match key {
        Key::Esc => Some(PaneAction::Cancel),
        Key::Up | Key::Down => {
            let delta = if key == Key::Up { -1 } else { 1 };
            if state.pane == Pane::Left {
                state.group = clamp(state.group.cast_signed() + delta, visible_groups(&state).len());
                state.row = 0;
            } else {
                let rows = highlighted(&state).group.map_or(0, |g| g.rows.len());
                state.row = clamp(state.row.cast_signed() + delta, rows);
            }
            None
        }
        Key::Left => {
            state.pane = Pane::Left;
            None
        }
        Key::Right => {
            if highlighted(&state).group.is_some_and(|g| !g.rows.is_empty()) {
                state.pane = Pane::Right;
            }
            None
        }
        Key::Enter => {
            let has_rows = highlighted(&state).group.is_some_and(|g| !g.rows.is_empty());
            if state.pane == Pane::Left {
                if has_rows {
                    state.pane = Pane::Right;
                }
                None
            } else {
                pair(&state).map(|(group, row)| PaneAction::Select { group, row })
            }
        }
        Key::AltS => pair(&state).map(|(group, row)| PaneAction::Favorite { group, row }),
        Key::CtrlD | Key::AltD => pair(&state).map(|(group, row)| PaneAction::SubagentToggle { group, row }),
        Key::CtrlR => Some(PaneAction::Reload),
        Key::CtrlA => Some(PaneAction::Add),
        Key::Backspace => {
            state.filter.pop();
            state.group = 0;
            state.row = 0;
            None
        }
        Key::Char(c) => {
            state.filter.push(c);
            state.group = 0;
            state.row = 0;
            None
        }
        Key::Other => None,
    };
    PaneStep { state, action }
}

/// Pasted `text` extends the filter, on one line, as its letters typed would; it is never read as keys.
#[must_use]
pub fn paste<T>(mut state: PaneState<T>, text: &str) -> PaneState<T> {
    state.filter.push_str(&crate::text::one_line(text));
    state.group = 0;
    state.row = 0;
    state
}

/// Colours of the renderer. The default is no colour.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderOptions {
    /// Rows the right pane's list box has (its height); the list scrolls past them.
    pub max_rows: usize,
    /// The highlighted cell (the cursor's row, or the cursor's group while the cursor is in the left pane).
    pub highlight: Style,
    /// The group that owns the highlighted row while the cursor is in the right pane.
    pub owner: Style,
    /// The box characters.
    pub border: Style,
    /// Quiet text: the column header, the counts, the detail line under the list.
    pub muted: Style,
    /// The left pane shows no counts: the groups are single things (a provider to sign in to).
    pub no_counts: bool,
}

/// Pads or cuts `text` to exactly `cols` cells; a cut ends in `…`.
fn cell(text: &str, cols: usize) -> String {
    let mut out = String::new();
    let mut width = 0;
    if text.width() > cols {
        let budget = cols.saturating_sub(1);
        for ch in text.chars() {
            let w = ch.width().unwrap_or(0);
            if width + w > budget {
                break;
            }
            out.push(ch);
            width += w;
        }
        if cols > 0 {
            out.push('…');
            width += 1;
        }
    } else {
        out.push_str(text);
        width = text.width();
    }
    out.extend(std::iter::repeat_n(' ', cols.saturating_sub(width)));
    out
}

/// First index of a window of `size` rows that keeps `cursor` visible.
fn window_start(cursor: usize, total: usize, size: usize) -> usize {
    if total <= size {
        return 0;
    }
    let start = cursor.cast_signed() - (size / 2).cast_signed();
    let last = (total - size).cast_signed();
    usize::try_from(start.min(last).max(0)).unwrap_or(0)
}

/// One text cell of the right pane and whether it is the highlighted one.
struct Item {
    text: String,
    active: bool,
    /// Drawn muted unless it is the highlighted row ([`Row::dim`]).
    dim: bool,
}

/// How many of the columns `widths` fit whole beside a label of `label_width` in `cols` cells. A column that would be cut
/// says nothing, so it goes; the line under the list has all of them for the highlighted row.
fn columns_that_fit(label_width: usize, widths: &[usize], cols: usize) -> usize {
    // The cursor, the mark and the star come before the label, and two blanks before each column.
    let mut used = 3 + label_width;
    widths
        .iter()
        .take_while(|&&width| {
            used += 2 + width;
            used <= cols
        })
        .count()
}

/// The text of a row: cursor, mark, star, label, then the detail or the aligned columns.
fn row_text<T>(row: &Row<T>, cursor: bool, label_width: usize, widths: &[usize]) -> String {
    let head = format!(
        "{}{}{}{}",
        if cursor { "›" } else { " " },
        row.mark,
        if row.favorite { "★" } else { " " },
        row.label
    );
    match &row.columns {
        None => format!("{head}  {}", row.detail),
        Some(_) if widths.is_empty() => head,
        Some(columns) => {
            let pad = " ".repeat(label_width.saturating_sub(row.label.width()));
            let cells: Vec<String> = columns
                .iter()
                .zip(widths)
                .map(|(c, &w)| format!("{c}{}", " ".repeat(w.saturating_sub(c.width()))))
                .collect();
            format!("{head}{pad}  {}", cells.join("  "))
        }
    }
}

/// Column widths of the rows of the highlighted group: the label column and each cell column, so the columns line up
/// (the header's headings count too).
fn column_widths<T>(rows: &[&Row<T>], head: &[String]) -> (usize, Vec<usize>) {
    let label_width = rows
        .iter()
        .map(|r| r.label.width())
        .chain(head.first().map(|h| h.width()))
        .max()
        .unwrap_or(0);
    let column_count = rows
        .iter()
        .map(|r| r.columns.as_ref().map_or(0, Vec::len))
        .max()
        .unwrap_or(0)
        .max(head.len().saturating_sub(1));
    let widths = (0..column_count)
        .map(|i| {
            rows.iter()
                .filter_map(|r| r.columns.as_ref().and_then(|c| c.get(i)))
                .map(|c| c.width())
                .chain(head.get(i + 1).map(|h| h.width()))
                .max()
                .unwrap_or(0)
        })
        .collect();
    (label_width, widths)
}

/// The column header line: three cells for the cursor, mark and star, then the label heading and the column headings
/// aligned like the rows.
fn head_text(head: &[String], label_width: usize, widths: &[usize]) -> String {
    let label = head.first().map_or("", String::as_str);
    let pad = " ".repeat(label_width.saturating_sub(label.width()));
    let cells: Vec<String> = head
        .iter()
        .skip(1)
        .zip(widths)
        .map(|(c, &w)| format!("{c}{}", " ".repeat(w.saturating_sub(c.width()))))
        .collect();
    if cells.is_empty() {
        return format!("   {label}");
    }
    format!("   {label}{pad}  {}", cells.join("  "))
}

/// A left-pane cell: the text, then the count right-aligned in `cols` cells.
fn with_count(text: &str, count: usize, cols: usize) -> String {
    let count = count.to_string();
    let room = cols.saturating_sub(count.width() + 1);
    format!("{} {count}", cell(text, room))
}

/// The right pane's lines: the rows, then the help lines after a blank line.
fn right_items<T>(rows: &[&Row<T>], cursor: Option<usize>, help: &[String], widths: (usize, &[usize])) -> Vec<Item> {
    let mut items: Vec<Item> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let active = cursor == Some(i);
            Item {
                text: row_text(row, active, widths.0, widths.1),
                active,
                dim: row.dim,
            }
        })
        .collect();
    if !help.is_empty() {
        if !items.is_empty() {
            items.push(Item {
                text: String::new(),
                active: false,
                dim: false,
            });
        }
        items.extend(help.iter().map(|line| Item {
            text: format!("  {line}"),
            active: false,
            dim: false,
        }));
    }
    items
}

/// One cell of the left pane: the group's mark and label, highlighted when the cursor is on it.
fn left_span(text: &str, cols: usize, active: bool, owner: bool, options: &RenderOptions) -> Span<'static> {
    let text = cell(text, cols);
    if active {
        Span::styled(text, options.highlight)
    } else if owner {
        Span::styled(text, options.owner)
    } else {
        Span::raw(text)
    }
}

/// The rows the list box gets when the body is `height` lines tall: the lines around the box (its border, the header,
/// the detail line) and `reserved` other lines (a notice) come off the height. At least one row.
pub fn fit_rows<T>(state: &PaneState<T>, width: u16, height: u16, reserved: usize) -> usize {
    let plain = RenderOptions {
        max_rows: 1,
        ..RenderOptions::default()
    };
    let around = body_lines(state, width, &plain).len().saturating_sub(1);
    usize::from(height).saturating_sub(around + reserved).max(1)
}

/// One group's cell of the left pane: the focus marker, its mark and label, and the row count on the right.
fn group_span<T>(
    visible: &VisibleGroup<'_, T>,
    focused: bool,
    owner: bool,
    cols: usize,
    options: &RenderOptions,
) -> Span<'static> {
    let cursor = if focused { "›" } else { " " };
    let text = format!("{cursor}{} {}", visible.group.mark, visible.group.label);
    let text = if options.no_counts {
        text
    } else {
        with_count(&text, visible.rows.len(), cols)
    };
    left_span(&text, cols, focused, owner, options)
}

/// The help of a group in a box of `cols` cells: two blanks before the text and one after it.
fn wrapped_help(help: &[String], cols: usize) -> Vec<String> {
    help.iter()
        .flat_map(|line| crate::text::wrap(&Line::raw(line.clone()), cols.saturating_sub(3)))
        .map(|line| line.to_string())
        .collect()
}

/// The body of the selector (everything under the overlay's title and hint): the two-pane box, the help lines and
/// the footer of the highlighted row. Every line is exactly the body width (at least `MIN_PANE_COLS - 2`).
pub fn body_lines<T>(state: &PaneState<T>, width: u16, options: &RenderOptions) -> Vec<Line<'static>> {
    let inner = (MIN_PANE_COLS - 2).max(usize::from(width));
    let left_cols = LEFT_MAX.min(LEFT_MIN.max(inner * 2 / 5));
    let right_cols = inner - left_cols - 1;
    let box_inner = right_cols.saturating_sub(2);

    let groups = visible_groups(state);
    let left_cursor = clamp(state.group.cast_signed(), groups.len());
    let current = groups.get(left_cursor);
    let rows: Vec<&Row<T>> = current.map(|g| g.rows.clone()).unwrap_or_default();
    let help = wrapped_help(current.map_or(&[][..], |g| g.group.help.as_slice()), box_inner);
    let right_cursor = clamp(state.row.cast_signed(), rows.len());
    let on_right = state.pane == Pane::Right;

    let (label_width, mut widths) = column_widths(&rows, &state.header);
    widths.truncate(columns_that_fit(label_width, &widths, box_inner));
    let cursor = on_right.then_some(right_cursor);
    let items = right_items(&rows, cursor, &help, (label_width, &widths));
    let footer = rows.get(right_cursor).and_then(|r| r.footer.clone());
    let quiet = options.muted;

    let body_rows = options.max_rows.max(1);
    let left_start = window_start(left_cursor, groups.len(), body_rows);
    let right_start = window_start(right_cursor, items.len(), body_rows);
    let border = |text: String| Span::styled(text, options.border);
    let gap = " ".repeat(left_cols + 1);

    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(vec![
        Span::raw(gap.clone()),
        border(format!("╭{}╮", "─".repeat(box_inner))),
    ]));
    if !state.header.is_empty() {
        let head = cell(&head_text(&state.header, label_width, &widths), box_inner);
        lines.push(Line::from(vec![
            Span::raw(gap.clone()),
            border("│".into()),
            Span::styled(head, quiet),
            border("│".into()),
        ]));
    }
    for i in 0..body_rows {
        let gi = left_start + i;
        let left = match groups.get(gi) {
            Some(visible) => group_span(
                visible,
                gi == left_cursor && !on_right,
                gi == left_cursor,
                left_cols,
                options,
            ),
            None => Span::raw(" ".repeat(left_cols)),
        };
        let right = match items.get(right_start + i) {
            Some(item) => {
                let text = cell(&item.text, box_inner);
                if item.active {
                    Span::styled(text, options.highlight)
                } else if item.dim {
                    Span::styled(text, options.muted)
                } else {
                    Span::raw(text)
                }
            }
            None => Span::raw(" ".repeat(box_inner)),
        };
        lines.push(Line::from(vec![
            left,
            Span::raw(" "),
            border("│".into()),
            right,
            border("│".into()),
        ]));
    }
    lines.push(Line::from(vec![
        Span::raw(gap),
        border(format!("╰{}╯", "─".repeat(box_inner))),
    ]));
    if let Some(footer) = footer {
        lines.push(Line::styled(cell(&format!("  {footer}"), inner), quiet));
    }
    if groups.is_empty() {
        // The first content row says so; the box stays as drawn, so the frame keeps its height.
        lines[1] = Line::raw(cell("no matches", inner));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    #[test]
    fn a_narrow_list_leaves_out_the_columns_that_do_not_fit() {
        // 3 cells before the label, the label of 10, then 2 blanks before each column.
        for (cols, fit) in [(12, 0), (17, 0), (18, 1), (24, 1), (25, 2), (99, 2)] {
            assert_eq!(columns_that_fit(10, &[3, 5], cols), fit, "{cols}");
        }
    }

    fn row(label: &str, value: u32) -> Row<u32> {
        Row {
            label: label.into(),
            detail: format!("{value}k"),
            columns: None,
            footer: None,
            favorite: false,
            mark: " ".into(),
            dim: false,
            search: label.to_lowercase(),
            value,
        }
    }

    /// Without room for a column a row ends with its name: blanks after it would cut a name that just fits.
    #[test]
    fn a_row_without_columns_ends_with_its_name() {
        let mut gamma = row("gamma", 3);
        gamma.columns = Some(vec!["200k".into()]);
        assert_eq!(row_text(&gamma, false, 8, &[]), "   gamma");
        assert_eq!(row_text(&gamma, true, 8, &[5]), "›  gamma     200k ");
    }

    fn group(label: &str, rows: Vec<Row<u32>>) -> Group<u32> {
        Group {
            label: label.into(),
            mark: "•".into(),
            rows,
            help: Vec::new(),
        }
    }

    fn fixture() -> PaneState<u32> {
        let mut alpha = row("alpha", 1);
        alpha.mark = "●".into();
        let mut beta = row("beta", 2);
        beta.favorite = true;
        beta.footer = Some("beta footer".into());
        let mut gamma = row("gamma", 3);
        gamma.columns = Some(vec!["200k".into(), "on".into()]);
        let mut local = group("Local", vec![alpha, beta, gamma]);
        local.help = vec!["hint line".into()];
        let remote = group("Remote", vec![row("delta", 4)]);
        let empty = group("Empty", Vec::new());
        PaneState::new(vec![local, remote, empty], "")
    }

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    fn press(state: PaneState<u32>, code: KeyCode) -> PaneStep<u32> {
        handle_key(state, key(code, KeyModifiers::NONE))
    }

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    fn options() -> RenderOptions {
        RenderOptions {
            max_rows: 12,
            highlight: Style::new().fg(Color::Yellow),
            owner: Style::new().fg(Color::Blue),
            border: Style::new().fg(Color::Gray),
            muted: Style::new(),
            no_counts: false,
        }
    }

    #[test]
    fn down_and_up_move_the_group_and_reset_the_row() {
        let mut state = fixture();
        state.row = 2;
        let step = press(state, KeyCode::Down);
        assert_eq!((step.state.group, step.state.row), (1, 0));
        assert!(step.action.is_none());
        let step = press(step.state, KeyCode::Up);
        assert_eq!((step.state.group, step.state.row), (0, 0));
        // clamped at the top
        let step = press(step.state, KeyCode::Up);
        assert_eq!(step.state.group, 0);
    }

    #[test]
    fn down_and_up_move_the_row_in_the_right_pane_and_clamp() {
        let mut state = fixture();
        state.pane = Pane::Right;
        let step = press(state, KeyCode::Down);
        assert_eq!(step.state.row, 1);
        let step = press(PaneState { row: 2, ..step.state }, KeyCode::Down);
        assert_eq!(step.state.row, 2, "clamped at the last row");
        let step = press(PaneState { row: 0, ..step.state }, KeyCode::Up);
        assert_eq!(step.state.row, 0, "clamped at the first row");
    }

    #[test]
    fn left_and_right_switch_panes() {
        let state = fixture();
        let step = press(state, KeyCode::Right);
        assert_eq!(step.state.pane, Pane::Right);
        let step = press(step.state, KeyCode::Left);
        assert_eq!(step.state.pane, Pane::Left);
    }

    #[test]
    fn right_does_nothing_on_a_group_without_rows() {
        let mut state = fixture();
        state.group = 2;
        let step = press(state, KeyCode::Right);
        assert_eq!(step.state.pane, Pane::Left);
    }

    #[test]
    fn enter_on_left_enters_the_right_pane_only_with_rows() {
        let step = press(fixture(), KeyCode::Enter);
        assert_eq!(step.state.pane, Pane::Right);
        assert!(step.action.is_none());
        let mut empty = fixture();
        empty.group = 2;
        let step = press(empty, KeyCode::Enter);
        assert_eq!(step.state.pane, Pane::Left);
        assert!(step.action.is_none());
    }

    #[test]
    fn enter_on_right_selects_the_highlighted_row() {
        let mut state = fixture();
        state.pane = Pane::Right;
        state.row = 1;
        let step = press(state, KeyCode::Enter);
        match step.action {
            Some(PaneAction::Select { group, row }) => {
                assert_eq!(group.label, "Local");
                assert_eq!(row.label, "beta");
                assert_eq!(row.value, 2);
            }
            other => panic!("expected select, got {other:?}"),
        }
    }

    #[test]
    fn enter_on_right_with_no_row_does_nothing() {
        let mut state = fixture();
        state.group = 2;
        state.pane = Pane::Right;
        let step = press(state, KeyCode::Enter);
        assert!(step.action.is_none());
    }

    #[test]
    fn escape_cancels() {
        let step = press(fixture(), KeyCode::Esc);
        assert_eq!(step.action, Some(PaneAction::Cancel));
    }

    #[test]
    fn alt_s_asks_for_a_favourite_toggle_on_the_highlighted_row() {
        let mut state = fixture();
        state.pane = Pane::Right;
        let step = handle_key(state.clone(), key(KeyCode::Char('s'), KeyModifiers::ALT));
        match step.action {
            Some(PaneAction::Favorite { row, .. }) => assert_eq!(row.label, "alpha"),
            other => panic!("expected favorite, got {other:?}"),
        }
        assert_eq!(step.state, state, "the state is unchanged");
        // nothing highlighted: no action
        let mut empty = fixture();
        empty.group = 2;
        assert!(
            handle_key(empty, key(KeyCode::Char('s'), KeyModifiers::ALT))
                .action
                .is_none()
        );
    }

    /// Ctrl+D and Alt+D both ask for the subagent-capability toggle on the highlighted row (Alt+D is for terminals
    /// that keep Ctrl+D for themselves), and neither touches the state.
    #[test]
    fn ctrl_d_and_alt_d_ask_for_the_subagent_toggle_on_the_highlighted_row() {
        let mut state = fixture();
        state.pane = Pane::Right;
        state.row = 2;
        for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            let step = handle_key(state.clone(), key(KeyCode::Char('d'), modifiers));
            match step.action {
                Some(PaneAction::SubagentToggle { row, .. }) => assert_eq!(row.label, "gamma"),
                other => panic!("expected subagent toggle for {modifiers:?}, got {other:?}"),
            }
            assert_eq!(step.state, state, "the state is unchanged");
        }
        let mut empty = fixture();
        empty.group = 2;
        assert!(
            handle_key(empty, key(KeyCode::Char('d'), KeyModifiers::CONTROL))
                .action
                .is_none()
        );
    }

    /// A dim row is drawn in the muted colour when the cursor is elsewhere, and in the accent colour when it is on
    /// it: dimming never hides the cursor.
    #[test]
    fn a_dim_row_draws_muted_until_the_cursor_is_on_it() {
        let mut beta = row("beta", 2);
        beta.dim = true;
        let state = PaneState::new(vec![group("Local", vec![row("alpha", 1), beta])], "");
        let colours = |state: &PaneState<u32>| -> Vec<Option<Color>> {
            let options = RenderOptions {
                max_rows: 10,
                muted: Style::default().fg(Color::DarkGray),
                highlight: Style::default().fg(Color::Green),
                ..RenderOptions::default()
            };
            body_lines(state, 80, &options)
                .iter()
                .flat_map(|line| line.spans.iter())
                .filter(|span| span.content.contains("beta"))
                .map(|span| span.style.fg)
                .collect()
        };
        assert_eq!(colours(&state), [Some(Color::DarkGray)], "the dim row is muted");
        let mut on = state;
        on.pane = Pane::Right;
        on.row = 1;
        assert_eq!(colours(&on), [Some(Color::Green)], "the cursor stays the accent");
    }

    #[test]
    fn ctrl_r_asks_for_a_reload() {
        let step = handle_key(fixture(), key(KeyCode::Char('r'), KeyModifiers::CONTROL));
        assert_eq!(step.action, Some(PaneAction::Reload));
    }

    #[test]
    fn printable_keys_extend_the_filter_and_reset_the_cursor() {
        let mut state = fixture();
        state.group = 1;
        state.row = 1;
        let step = press(state, KeyCode::Char('b'));
        assert_eq!(step.state.filter, "b");
        assert_eq!((step.state.group, step.state.row), (0, 0));
        assert!(step.action.is_none());
        let step = press(step.state, KeyCode::Char('é'));
        assert_eq!(step.state.filter, "bé", "any non-control character is typed");
    }

    #[test]
    fn backspace_removes_the_last_character() {
        let mut state = fixture();
        state.filter = "bé".into();
        state.row = 3;
        let step = press(state, KeyCode::Backspace);
        assert_eq!(step.state.filter, "b");
        assert_eq!((step.state.group, step.state.row), (0, 0));
        let step = press(step.state, KeyCode::Backspace);
        let step = press(step.state, KeyCode::Backspace);
        assert_eq!(step.state.filter, "", "backspace on an empty filter does nothing");
    }

    #[test]
    fn control_characters_and_unbound_keys_do_nothing() {
        let state = fixture();
        let step = handle_key(state.clone(), key(KeyCode::Char('x'), KeyModifiers::CONTROL));
        assert_eq!(
            step,
            PaneStep {
                state: state.clone(),
                action: None
            }
        );
        let step = handle_key(state.clone(), key(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(step, PaneStep { state, action: None });
    }

    #[test]
    fn filter_matches_labels_and_search_text() {
        let mut state = fixture();
        state.filter = "  DEL ".into();
        let groups = visible_groups(&state);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].group.label, "Remote");
        assert_eq!(groups[0].rows.len(), 1);

        state.filter = "local".into();
        let groups = visible_groups(&state);
        assert_eq!(groups[0].rows.len(), 3, "a label match shows every row");

        // A word of the row's search text that its label does not hold.
        let mut hidden_word = fixture();
        hidden_word.groups[0].rows[0].search = "alpha anthropic".into();
        hidden_word.filter = "anthropic".into();
        let found: Vec<&str> = visible_groups(&hidden_word)
            .iter()
            .flat_map(|g| g.rows.iter().map(|r| r.label.as_str()))
            .collect();
        assert_eq!(found, ["alpha"]);

        state.filter = "zzz".into();
        assert_eq!(visible_groups(&state).len(), 0);
        assert!(highlighted(&state).group.is_none());
        assert!(highlighted(&state).row.is_none());
    }

    #[test]
    fn highlighted_clamps_the_cursor() {
        let mut state = fixture();
        state.group = 99;
        state.row = 99;
        let h = highlighted(&state);
        assert_eq!(h.group.map(|g| g.group.label.as_str()), Some("Empty"));
        assert!(h.row.is_none());
        state.group = 0;
        let h = highlighted(&state);
        assert_eq!(h.row.map(|r| r.label.as_str()), Some("gamma"));
    }

    #[test]
    fn render_at_80_columns_has_exact_width_and_a_box() {
        let state = fixture();
        let lines = body_lines(&state, 80, &options());
        let rows = text(&lines);
        assert!(rows.iter().all(|r| r.chars().count() == 80), "{rows:#?}");
        assert!(
            rows[0].starts_with(&" ".repeat(31)),
            "left column is 30 cells: {:?}",
            rows[0]
        );
        assert!(
            rows[1].contains("›"),
            "the group cursor shows on the left: {:?}",
            rows[1]
        );
        assert!(rows[1].contains("Local"));
        assert!(
            rows[1].contains("alpha"),
            "right pane lists the group's rows: {:?}",
            rows[1]
        );
        assert!(rows.iter().any(|r| r.contains("hint line")), "help lines are shown");
        assert_eq!(
            lines.len(),
            1 + 12 + 1,
            "box top, the list box's 12 rows (it fills its height), box bottom"
        );
    }

    #[test]
    fn render_at_120_columns_shows_the_footer_and_the_favourite_star() {
        let mut state = fixture();
        state.pane = Pane::Right;
        state.row = 1;
        let lines = body_lines(&state, 120, &options());
        let rows = text(&lines);
        assert!(rows.iter().all(|r| r.chars().count() == 120));
        assert!(rows.iter().any(|r| r.contains("★beta")), "favourite star: {rows:#?}");
        assert!(
            rows.iter().any(|r| r.contains("beta footer")),
            "footer of the highlighted row"
        );
        // the cursor is on beta in the right pane
        assert!(rows.iter().any(|r| r.contains("›")));
    }

    #[test]
    fn render_aligns_columns_and_marks_the_cursor_row() {
        let mut state = fixture();
        // A second row with columns, its label and first cell shorter than gamma's.
        state.groups[0].rows[1].columns = Some(vec!["8k".into(), "off".into()]);
        state.pane = Pane::Right;
        state.row = 2;
        let lines = body_lines(&state, 80, &options());
        let rows = text(&lines);
        let gamma = rows.iter().find(|r| r.contains("gamma")).expect("gamma row");
        assert!(gamma.contains("›"), "cursor on gamma: {gamma}");
        assert!(gamma.contains("200k  on"), "columns are joined: {gamma}");
        let beta = rows.iter().find(|r| r.contains("beta")).expect("beta row");
        // The cell a text starts at: every character of these rows is one cell wide.
        let cell_of = |row: &str, text: &str| {
            row.rfind(text)
                .and_then(|at| row.get(..at))
                .map(|head| head.chars().count())
        };
        assert_eq!(
            cell_of(beta, "off"),
            cell_of(gamma, "on"),
            "the second column lines up:\n{beta}\n{gamma}"
        );
    }

    #[test]
    fn render_highlights_the_cursor_cell_and_owner_group() {
        let mut state = fixture();
        state.pane = Pane::Right;
        let lines = body_lines(&state, 80, &options());
        let highlighted_cells: Vec<&str> = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .filter(|s| s.style.fg == Some(Color::Yellow))
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(
            highlighted_cells.len(),
            1,
            "one highlighted cell: {highlighted_cells:?}"
        );
        assert!(highlighted_cells[0].contains("alpha"));
        let owner = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .any(|s| s.style.fg == Some(Color::Blue) && s.content.contains("Local"));
        assert!(
            owner,
            "the owner group is coloured while the cursor is in the right pane"
        );
    }

    #[test]
    fn render_scrolls_the_right_list_to_keep_the_cursor_visible() {
        let rows: Vec<Row<u32>> = (0..30).map(|i| row(&format!("m{i:02}"), i)).collect();
        let mut state = PaneState::new(vec![group("Many", rows)], "");
        state.pane = Pane::Right;
        state.row = 25;
        let opts = RenderOptions {
            max_rows: 5,
            ..options()
        };
        let lines = body_lines(&state, 80, &opts);
        let rows = text(&lines);
        assert_eq!(lines.len(), 1 + 5 + 1);
        assert!(
            rows.iter().any(|r| r.contains("m25")),
            "cursor row is in the window: {rows:#?}"
        );
        assert!(!rows.iter().any(|r| r.contains("m00")), "the top is scrolled away");
    }

    #[test]
    fn render_says_no_matches_when_the_filter_hides_everything() {
        let mut state = fixture();
        state.filter = "zzz".into();
        let rows = text(&body_lines(&state, 80, &options()));
        assert!(rows[1].trim_end() == "no matches", "{rows:#?}");
        assert_eq!(rows[1].chars().count(), 80);
    }

    #[test]
    fn render_uses_min_width_below_forty_columns() {
        let rows = text(&body_lines(&fixture(), 20, &options()));
        assert!(rows.iter().all(|r| r.chars().count() == MIN_PANE_COLS - 2));
    }

    #[test]
    fn cell_cuts_wide_text_with_an_ellipsis() {
        assert_eq!(cell("abcdef", 4), "abc…");
        assert_eq!(cell("ab", 4), "ab  ");
        assert_eq!(cell("日本語", 4), "日… ");
    }
}
