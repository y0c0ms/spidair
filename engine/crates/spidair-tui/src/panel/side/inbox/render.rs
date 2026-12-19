//! Drawing the Inbox view: the S2 strip, the three lists (A3 threads, Q1 questions, P1 progress log) and the foot rows.

use std::ops::Range;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use spidair_session::{Progress, Question, Speaker, Thread, ThreadLine, unread_counts};
use time::{Date, OffsetDateTime, UtcOffset};

use super::{Action, Hit, InboxView, List, OLDER, is_open};
use crate::panel::side::RenderCtx;
use crate::panel::side::foot;
use crate::text;
use crate::theme::{Theme, Token};

/// Rows the strip takes at the top of the body: the names and the rule under them.
pub(super) const STRIP_ROWS: usize = 2;
/// Columns a thread line's `you 20:11 ` (or `me  20:12 `) takes before its text.
const LINE_PREFIX: usize = 10;
/// Columns the unread mark and the indent take in front of a thread line.
const THREAD_INDENT: usize = 2;
/// The body's line while the list has nothing to show.
const EMPTY_ANSWERS: &str = "No answers yet. When you message the agent while it runs, the thread appears here.";
const EMPTY_QUESTIONS: &str = "No questions. When the agent asks you something, it appears here.";
const EMPTY_PROGRESS: &str = "No progress today. Milestones the agent reports appear here.";
/// The body's line while the list is empty but its done ones are hidden.
const ALL_DONE: &str = "nothing open · f shows the done ones";
/// The body's line while the answers filter matches nothing.
const NO_MATCH_UNREAD: &str = "No answers match the filter. u shows all, / changes the search.";
/// The empty answers list with a search applied: `esc` drops it (`u` does not).
const NO_MATCH_SEARCH: &str = "No answers match the search. esc clears the search, / changes it.";

/// The local calendar day of unix time `at_ms` at `offset_secs` east of UTC.
pub(super) fn day_of(at_ms: u64, offset_secs: i32) -> Date {
    local(at_ms, offset_secs).date()
}

/// The unix time `at_ms` as the local clock in `offset_secs` east of UTC.
fn local(at_ms: u64, offset_secs: i32) -> OffsetDateTime {
    let secs = i64::try_from(at_ms / 1000).unwrap_or(0);
    let utc = OffsetDateTime::from_unix_timestamp(secs).unwrap_or(OffsetDateTime::UNIX_EPOCH);
    utc.to_offset(UtcOffset::from_whole_seconds(offset_secs).unwrap_or(UtcOffset::UTC))
}

/// `HH:MM` of unix time `at_ms` locally.
fn clock(at_ms: u64, offset_secs: i32) -> String {
    let t = local(at_ms, offset_secs);
    format!("{:02}:{:02}", t.hour(), t.minute())
}

/// Text as one line: control characters (a newline included) become spaces, so a hostile text cannot break a row.
fn clean(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// `text` word-wrapped to `width` columns (at least one line; never empty).
fn wrap(text: &str, width: usize) -> Vec<String> {
    text::wrap(&Line::from(clean(text)), width.max(1))
        .iter()
        .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
        .collect()
}

/// A count as superscript digits (`⁹⁺` from ten on).
fn superscript(n: usize) -> String {
    const DIGITS: [char; 10] = ['⁰', '¹', '²', '³', '⁴', '⁵', '⁶', '⁷', '⁸', '⁹'];
    match n {
        0 => String::new(),
        1..=9 => n
            .to_string()
            .chars()
            .map(|c| DIGITS[usize::try_from(c.to_digit(10).unwrap_or(0)).unwrap_or(0)])
            .collect(),
        _ => "⁹⁺".to_owned(),
    }
}

/// Pads `line` with spaces to `width` columns and gives the whole row the background `bg`.
fn fill(mut line: Line<'static>, width: usize, bg: Style) -> Line<'static> {
    let used: usize = line.spans.iter().map(|s| text::width(&s.content)).sum();
    if used < width {
        line.spans.push(Span::raw(" ".repeat(width - used)));
    }
    for span in &mut line.spans {
        span.style = span.style.patch(bg);
    }
    line
}

/// The columns between two list names on the strip: two from 32 columns on, else one.
fn strip_sep(width: usize) -> usize {
    if width >= 32 { 2 } else { 1 }
}

/// One list's name on the strip: the list, its name with the unread count, and the columns it takes at the width the
/// strip was laid out for. A click on those columns shows the list.
pub(super) struct StripLabel {
    pub list: List,
    pub text: String,
    pub cols: Range<usize>,
}

/// The strip's names at `width`, in strip order, each with the columns it takes (the separators between them are in
/// none of them).
pub(super) fn strip_labels(view: &InboxView, width: usize) -> Vec<StripLabel> {
    let counts = unread_counts(&view.items);
    let sep = strip_sep(width);
    let mut x = 0;
    List::ALL
        .iter()
        .enumerate()
        .map(|(i, list)| {
            if i > 0 {
                x += sep;
            }
            let unread = match list {
                List::Answers => counts.threads,
                List::Questions => counts.questions,
                List::Progress => counts.progress,
            };
            let text = format!("{}{}", list.label(), superscript(unread));
            let start = x;
            x += text::width(&text);
            StripLabel {
                list: *list,
                text,
                cols: start..x,
            }
        })
        .collect()
}

/// The strip's two rows: the list names with their unread counts, and the rule under them with the current list's
/// part in accent.
fn strip(view: &InboxView, width: usize, theme: &Theme) -> (Line<'static>, Line<'static>) {
    let sep = " ".repeat(strip_sep(width));
    let mut names: Vec<Span<'static>> = Vec::new();
    let mut rule: Vec<Span<'static>> = Vec::new();
    for (i, label) in strip_labels(view, width).into_iter().enumerate() {
        if i > 0 {
            names.push(Span::raw(sep.clone()));
            rule.push(Span::raw(sep.clone()));
        }
        let on_show = label.list == view.list;
        let name_style = if on_show {
            theme.fg(Token::Text)
        } else {
            theme.fg(Token::Dim)
        };
        let (glyph, token) = if on_show {
            ("━", Token::Accent)
        } else {
            ("─", Token::Muted)
        };
        rule.push(Span::styled(glyph.repeat(text::width(&label.text)), theme.fg(token)));
        names.push(Span::styled(label.text, name_style));
    }
    (
        text::truncate(&Line::from(names), width, "…"),
        text::truncate(&Line::from(rule), width, "…"),
    )
}

/// The foot rows: an optional count row above the keys of the list on show.
fn foot_rows(view: &InboxView, today: Date) -> Vec<String> {
    let mut rows: Vec<String> = count_row(view, today).into_iter().collect();
    rows.extend(filter_row(view));
    rows.extend(keys(view));
    rows
}

/// The filters of the answers list in force: unread only, the search. `u` and `/` change them.
fn filter_row(view: &InboxView) -> Option<String> {
    if view.list != List::Answers || !view.filtering() {
        return None;
    }
    let mut parts = Vec::new();
    if view.unread_only {
        parts.push("unread only".to_owned());
    }
    let query = view.query.trim();
    if !query.is_empty() {
        parts.push(format!("search \"{}\"", clean(query)));
    }
    let (shown, total) = view.thread_counts();
    parts.push(format!("{shown} of {total} answers"));
    Some(format!("· {} — u or / to change", parts.join(" · ")))
}

/// The count row of the list on show: the done ones hidden (`f` shows them), or the yesterday line of the progress log.
fn count_row(view: &InboxView, today: Date) -> Option<String> {
    match view.list {
        List::Answers if view.show_done => Some("· showing done threads — f to hide".to_owned()),
        List::Answers => match view.threads_hidden() {
            0 => None,
            1 => Some("· 1 thread done — f to show".to_owned()),
            n => Some(format!("· {n} threads done — f to show")),
        },
        List::Questions if view.show_done => Some("· showing answered — f to hide".to_owned()),
        List::Questions => match view.questions_hidden() {
            0 => None,
            1 => Some("· 1 answered — f to show".to_owned()),
            n => Some(format!("· {n} answered — f to show")),
        },
        List::Progress if view.all_days => Some("· every day · f for today".to_owned()),
        List::Progress => {
            let yesterday = today.previous_day().unwrap_or(today);
            let count = view
                .progress()
                .into_iter()
                .filter(|p| day_of(p.at, view.offset_secs) == yesterday)
                .count();
            match count {
                0 => None,
                1 => Some("yesterday · 1 item ›".to_owned()),
                n => Some(format!("yesterday · {n} items ›")),
            }
        }
    }
}

/// The key legend of the list on show, one or two rows (the last row is the foot's last line).
fn keys(view: &InboxView) -> Vec<String> {
    if let Some(search) = &view.search_draft {
        return vec![format!("search: {}▏ · enter apply · esc cancel", clean(search))];
    }
    if view.draft.is_some() {
        return vec!["enter send · esc cancel".to_owned()];
    }
    match view.list {
        List::Answers => vec![
            "enter expand · r reply · d done".to_owned(),
            "u unread · / search · f done".to_owned(),
        ],
        List::Questions => vec!["← → pick · enter send".to_owned(), "e write · d dismiss".to_owned()],
        List::Progress => vec!["f all days · ↑↓ scroll".to_owned()],
    }
}

impl InboxView {
    /// The answers the list shows under the filters, and the answers it would show with none (the done ones only with `f`).
    pub(super) fn thread_counts(&self) -> (usize, usize) {
        let total = self
            .items
            .iter()
            .filter(|i| matches!(i, spidair_session::InboxItem::Thread(t) if self.show_done || !t.done))
            .count();
        (self.threads().len(), total)
    }

    /// The done threads that the answers list does not show.
    pub(super) fn threads_hidden(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i, spidair_session::InboxItem::Thread(t) if t.done))
            .count()
    }

    /// The answered or dismissed questions that the questions list does not show.
    pub(super) fn questions_hidden(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i, spidair_session::InboxItem::Question(q) if !is_open(q)))
            .count()
    }
}

/// Draws the view into `area`: the strip, the body with the list on show, and the foot.
pub(super) fn draw(view: &mut InboxView, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
    if area.height == 0 {
        return;
    }
    let width = usize::from(area.width);
    let theme = cx.theme;
    let (names, rule) = strip(view, width, theme);
    buf.set_line(area.x, area.y, &names, area.width);
    if area.height > 1 {
        buf.set_line(area.x, area.y + 1, &rule, area.width);
    }
    let today = day_of(view.now_ms, view.offset_secs);
    let rows = foot_rows(view, today);
    let foot_height = rows.len();
    let body_top = area.y + u16::try_from(STRIP_ROWS.min(usize::from(area.height))).unwrap_or(0);
    let body_height = usize::from(area.bottom().saturating_sub(body_top)).saturating_sub(foot_height);
    let key = BodyKey::of(view, width);
    if view.body_key.as_ref() != Some(&key) {
        let (lines, blocks, hits) = body_lines(view, width, today, theme);
        view.body = lines;
        view.blocks = blocks;
        view.hits = hits;
        view.body_key = Some(key);
        #[cfg(test)]
        {
            view.body_builds += 1;
        }
    }
    // The body follows the selected block when the selection, its lines or the body height change: a block that fits
    // is brought on screen with the least move, a taller one shows its top. Between changes the scroll is left alone,
    // so the wheel scrolls freely and a tall block cannot flip between its top and bottom on every frame.
    if let Some(selected) = view.selected_id(view.list)
        && let Some((_, range)) = view.blocks.iter().find(|(id, _)| *id == selected).cloned()
    {
        let key = (view.list, selected, range.clone(), body_height);
        if view.followed.as_ref() != Some(&key) {
            view.scroll = follow(view.scroll, &range, body_height);
            view.followed = Some(key);
        }
    }
    view.scroll = view.scroll.min(view.body.len().saturating_sub(body_height));
    for (i, line) in view.body.iter().skip(view.scroll).take(body_height).enumerate() {
        let y = body_top + u16::try_from(i).unwrap_or(u16::MAX);
        buf.set_line(area.x, y, line, area.width);
    }
    if view.body.is_empty() {
        let hidden = match view.list {
            List::Answers => view.threads_hidden(),
            List::Questions => view.questions_hidden(),
            List::Progress => 0,
        };
        let empty = match (view.list, hidden > 0 && !view.show_done) {
            _ if view.list == List::Answers && view.searched() => NO_MATCH_SEARCH,
            _ if view.list == List::Answers && view.filtering() => NO_MATCH_UNREAD,
            (_, true) => ALL_DONE,
            (List::Answers, false) => EMPTY_ANSWERS,
            (List::Questions, false) => EMPTY_QUESTIONS,
            (List::Progress, false) => EMPTY_PROGRESS,
        };
        for (i, part) in wrap(empty, width).into_iter().take(body_height).enumerate() {
            let y = body_top + u16::try_from(i).unwrap_or(u16::MAX);
            buf.set_line(area.x, y, &Line::styled(part, theme.fg(Token::Dim)), area.width);
        }
    }
    let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
    foot(area, buf, theme, &refs);
}

/// A list's selectable blocks: the id of each and the body lines it takes.
type Blocks = Vec<(String, Range<usize>)>;

/// What the cached body was built from: a change of any part rebuilds it. The items and the picks are behind `revision`;
/// the theme is fixed for the session, so it is not part of the key.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct BodyKey {
    revision: u64,
    width: usize,
    list: List,
    show_done: bool,
    all_days: bool,
    selected: Option<String>,
    draft: Option<(String, String)>,
}

impl BodyKey {
    fn of(view: &InboxView, width: usize) -> Self {
        Self {
            revision: view.revision,
            width,
            list: view.list,
            show_done: view.show_done,
            all_days: view.all_days,
            selected: view.selected_id(view.list),
            draft: view.draft.as_ref().map(|d| (d.question.clone(), d.text.clone())),
        }
    }
}

/// The body's lines for the list on show, the blocks among them (a block is what a selection picks) and the buttons
/// among them (what a click on one does).
fn body_lines(view: &InboxView, width: usize, today: Date, theme: &Theme) -> (Vec<Line<'static>>, Blocks, Vec<Hit>) {
    let selected = view.selected_id(view.list);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut blocks = Vec::new();
    let mut hits = Vec::new();
    match view.list {
        List::Answers => {
            let (recent, older) = view.thread_groups();
            let (rows, row_blocks, row_hits) = answer_rows(view, &recent, selected.as_deref(), 0, width, theme);
            lines.extend(rows);
            blocks.extend(row_blocks);
            hits.extend(row_hits);
            if !older.is_empty() {
                let start = lines.len();
                let arrow = if view.older_open { "▾" } else { "▸" };
                let noun = if older.len() == 1 { "answer" } else { "answers" };
                let header = Line::styled(format!("{arrow} older · {} {noun}", older.len()), theme.fg(Token::Dim));
                let on = selected.as_deref() == Some(OLDER);
                lines.extend(if on {
                    selection_fill(vec![header], width, theme)
                } else {
                    vec![header]
                });
                blocks.push((OLDER.to_owned(), start..lines.len()));
                if view.older_open {
                    let (rows, row_blocks, row_hits) =
                        answer_rows(view, &older, selected.as_deref(), lines.len(), width, theme);
                    lines.extend(rows);
                    blocks.extend(row_blocks);
                    hits.extend(row_hits);
                }
            }
        }
        List::Questions => {
            for question in view.questions() {
                let start = lines.len();
                let on = selected.as_deref() == Some(question.id.as_str());
                let pick = view.pick_of(question);
                let draft = view
                    .draft
                    .as_ref()
                    .filter(|d| d.question == question.id)
                    .map(|d| d.text.as_str());
                let (mut block, placed) = question_lines(question, width, view.offset_secs, pick, on, theme);
                if let Some(text) = draft {
                    block.push(draft_line(text, theme));
                }
                hits.extend(placed.into_iter().map(|p| Hit {
                    line: start + p.row,
                    cols: p.cols,
                    id: question.id.clone(),
                    action: p.action,
                }));
                lines.extend(if on { selection_fill(block, width, theme) } else { block });
                blocks.push((question.id.clone(), start..lines.len()));
            }
        }
        List::Progress => {
            lines = progress_lines(view, width, today, theme);
        }
    }
    (lines, blocks, hits)
}

/// The answers of a group as body rows: their lines, their blocks and their buttons. `top` is the body line the group
/// starts on.
fn answer_rows(
    view: &InboxView,
    threads: &[&Thread],
    selected: Option<&str>,
    top: usize,
    width: usize,
    theme: &Theme,
) -> (Vec<Line<'static>>, Blocks, Vec<Hit>) {
    let mut lines = Vec::new();
    let mut blocks = Vec::new();
    let mut hits = Vec::new();
    for thread in threads {
        let start = top + lines.len();
        let (block, placed) = answer_block(view, thread, selected, start, width, theme);
        blocks.push((thread.id.clone(), start..start + block.len()));
        lines.extend(block);
        hits.extend(placed);
    }
    (lines, blocks, hits)
}

/// One answer of the answers list, with the lines it takes and its buttons among them. Collapsed it is one line (its last
/// line: who, the time, the text), which `enter` expands to the thread's lines; an expanded and selected thread shows
/// `[reply]` and `[done]`.
fn answer_block(
    view: &InboxView,
    thread: &Thread,
    selected: Option<&str>,
    start: usize,
    width: usize,
    theme: &Theme,
) -> (Vec<Line<'static>>, Vec<Hit>) {
    let on = selected == Some(thread.id.as_str());
    if !view.expanded.contains(&thread.id) {
        let unread = !thread.done && thread.items.last().is_some_and(|l| l.from == Speaker::Me);
        let summary = thread.items.last().map_or_else(Line::default, |last| {
            thread_line(last, unread, width, view.offset_secs, thread.done, theme)
                .into_iter()
                .next()
                .unwrap_or_default()
        });
        return (
            if on {
                selection_fill(vec![summary], width, theme)
            } else {
                vec![summary]
            },
            Vec::new(),
        );
    }
    let mut block = thread_lines(thread, width, view.offset_secs, theme);
    let mut hits = Vec::new();
    if on {
        let mut placed = Vec::new();
        let buttons = vec![
            Button {
                label: "[reply]".to_owned(),
                style: theme.fg(Token::Accent),
                action: Action::Reply,
            },
            Button {
                label: "[done]".to_owned(),
                style: theme.fg(Token::Text),
                action: Action::Done,
            },
        ];
        push_buttons(&mut block, &mut placed, buttons, width);
        hits.extend(placed.into_iter().map(|p| Hit {
            line: start + p.row,
            cols: p.cols,
            id: thread.id.clone(),
            action: p.action,
        }));
    }
    block.push(Line::styled("─".repeat(width), theme.fg(Token::Muted)));
    (if on { selection_fill(block, width, theme) } else { block }, hits)
}

/// A thread (A3): its lines, you and me, each with its time; the unread mark leads the first.
fn thread_lines(thread: &Thread, width: usize, offset: i32, theme: &Theme) -> Vec<Line<'static>> {
    let unread = !thread.done && thread.items.last().is_some_and(|l| l.from == Speaker::Me);
    let mut out = Vec::new();
    for (i, line) in thread.items.iter().enumerate() {
        out.extend(thread_line(line, i == 0 && unread, width, offset, thread.done, theme));
    }
    out
}

/// One line of a thread, wrapped: `you` in accent, `me` in success, the time muted, the text plain (dim when done).
fn thread_line(
    line: &ThreadLine,
    mark: bool,
    width: usize,
    offset: i32,
    done: bool,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let text_width = width.saturating_sub(THREAD_INDENT + LINE_PREFIX).max(1);
    let (who, token) = match line.from {
        Speaker::You => ("you", Token::Accent),
        Speaker::Me => ("me ", Token::Success),
    };
    let text_token = if done { Token::Dim } else { Token::Text };
    let mark_text = if mark { "● " } else { "  " };
    let mut out = Vec::new();
    for (i, part) in wrap(&line.text, text_width).into_iter().enumerate() {
        let mut spans = if i == 0 {
            vec![
                Span::styled(mark_text, theme.fg(Token::Accent)),
                Span::styled(who, theme.fg(token)),
                Span::raw(" "),
                Span::styled(clock(line.at, offset), theme.fg(Token::Muted)),
                Span::raw(" "),
            ]
        } else {
            vec![Span::raw(" ".repeat(THREAD_INDENT + LINE_PREFIX))]
        };
        spans.push(Span::styled(part, theme.fg(text_token)));
        out.push(text::truncate(&Line::from(spans), width, "…"));
    }
    out
}

/// A question (Q1): the text, its option buttons (the picked one in accent), the default when there is one. While it is the
/// selected one and open, a row of its actions: `[send]` (with options), `[write]` and `[dismiss]`. An answered or
/// dismissed question shows what became of it. Returns the lines and the buttons among them.
fn question_lines(
    q: &Question,
    width: usize,
    offset: i32,
    pick: usize,
    on: bool,
    theme: &Theme,
) -> (Vec<Line<'static>>, Vec<Placed>) {
    let open = is_open(q);
    let text_width = width.saturating_sub(2).max(1);
    let mut out = Vec::new();
    let mut placed = Vec::new();
    for (i, part) in wrap(&q.text, text_width).into_iter().enumerate() {
        let mark = if i == 0 { "● " } else { "  " };
        let mark_token = if open { Token::Accent } else { Token::Muted };
        let text_token = if open { Token::Text } else { Token::Dim };
        out.push(Line::from(vec![
            Span::styled(mark, theme.fg(mark_token)),
            Span::styled(part, theme.fg(text_token)),
        ]));
    }
    if open && !q.options.is_empty() {
        let buttons: Vec<Button> = q
            .options
            .iter()
            .enumerate()
            .map(|(i, option)| {
                // Radio marks in the text colours, no backgrounds: dim text on a coloured background was unreadable,
                // and inside the selected question the row highlight replaced the button backgrounds (2026-12-07).
                let (mark, style) = if i == pick {
                    ("●", theme.fg(Token::Accent).add_modifier(Modifier::BOLD))
                } else {
                    ("○", theme.fg(Token::Text))
                };
                let recommended = q.recommended.as_deref() == Some(option.as_str());
                let tag = if recommended { " (recommended)" } else { "" };
                Button {
                    label: format!("{mark} {}{tag}", clean(option)),
                    style,
                    action: Action::Option(i),
                }
            })
            .collect();
        // One option per line: long options packed on a line ran together.
        for button in buttons {
            push_buttons(&mut out, &mut placed, vec![button], width);
        }
    }
    if on && open {
        let mut buttons = Vec::new();
        if !q.options.is_empty() {
            buttons.push(Button {
                label: "[send]".to_owned(),
                style: theme.fg(Token::Accent),
                action: Action::Send,
            });
        }
        buttons.push(Button {
            label: "[write]".to_owned(),
            style: theme.fg(Token::Text),
            action: Action::Write,
        });
        buttons.push(Button {
            label: "[dismiss]".to_owned(),
            style: theme.fg(Token::Text),
            action: Action::Dismiss,
        });
        push_buttons(&mut out, &mut placed, buttons, width);
    }
    if let Some(answer) = q.answer.as_deref() {
        let who = if q.by_default { "taken by default" } else { "answered" };
        let when = q.answered_at.map(|at| clock(at, offset)).unwrap_or_default();
        out.push(Line::styled(
            format!("  {who} {when}: {}", clean(answer)),
            theme.fg(Token::Dim),
        ));
    } else if q.done {
        out.push(Line::styled("  dismissed", theme.fg(Token::Dim)));
    } else {
        let mut meta = format!("  {}{}", clock(q.asked_at, offset), run_note(q));
        if let Some(default) = q.default.as_deref() {
            meta = format!("{meta} · default if no answer: {}", clean(default));
        }
        out.push(Line::styled(meta, theme.fg(Token::Muted)));
    }
    (
        out.into_iter().map(|l| text::truncate(&l, width, "…")).collect(),
        placed,
    )
}

/// The asker of a question that a subagent run asked, as the meta line shows it (` · from <agent>`), and that the
/// session's own agent asked too (` · also asked by the agent`); empty otherwise.
fn run_note(q: &Question) -> String {
    let from = q
        .run
        .as_ref()
        .map_or_else(String::new, |run| format!(" · from {}", clean(&run.agent)));
    let also = if q.also_asked {
        " · also asked by the agent"
    } else {
        ""
    };
    format!("{from}{also}")
}

/// The draft line under a question: the text being written, with its caret.
fn draft_line(text: &str, theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled("  answer: ", theme.fg(Token::Accent)),
        Span::styled(clean(text), theme.fg(Token::Text)),
        Span::styled("▏", theme.fg(Token::Accent)),
    ])
}

/// A selected block's lines, each filled to the column with the selection's background.
fn selection_fill(lines: Vec<Line<'static>>, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|l| fill(l, width, theme.bg(Token::SelectedBg)))
        .collect()
}

/// A button of a body row: its label, its style and what a click on it does.
struct Button {
    label: String,
    style: Style,
    action: Action,
}

/// Where a button of a block sits: its row counted from the block's first line, and its columns.
struct Placed {
    row: usize,
    cols: Range<usize>,
    action: Action,
}

/// Appends `buttons` to `out` as rows: two columns in from the left, one column between buttons, and a button that does
/// not fit on a row starts the next one. `placed` gets where each button sits.
fn push_buttons(out: &mut Vec<Line<'static>>, placed: &mut Vec<Placed>, buttons: Vec<Button>, width: usize) {
    if buttons.is_empty() {
        return;
    }
    let mut spans: Vec<Span<'static>> = vec![Span::raw("  ")];
    let mut used = 2usize;
    for button in buttons {
        let cells = text::width(&button.label);
        if used > 2 && used + 1 + cells > width {
            out.push(Line::from(std::mem::replace(&mut spans, vec![Span::raw("  ")])));
            used = 2;
        }
        if used > 2 {
            spans.push(Span::raw(" "));
            used += 1;
        }
        placed.push(Placed {
            row: out.len(),
            cols: used..used + cells,
            action: button.action,
        });
        spans.push(Span::styled(button.label, button.style));
        used += cells;
    }
    out.push(Line::from(spans));
}

/// The progress log (P1): today's milestones (all days with `f`), grouped under a heading per track (a milestone with no
/// track is grouped under its run's agent, or `session` when the session's own agent reported it). The heading shows
/// only when there is more than one group or a track or run is named.
fn progress_lines(view: &InboxView, width: usize, today: Date, theme: &Theme) -> Vec<Line<'static>> {
    let mut groups: Vec<(String, Vec<&Progress>)> = Vec::new();
    for p in view.shown_progress() {
        let name = progress_group(p);
        match groups.iter_mut().find(|(group, _)| *group == name) {
            Some((_, items)) => items.push(p),
            None => groups.push((name, vec![p])),
        }
    }
    let named = groups.len() > 1
        || groups
            .iter()
            .flat_map(|(_, items)| items.iter())
            .any(|p| p.track.is_some() || p.run.is_some());
    let mut out = Vec::new();
    for (name, items) in groups {
        if named {
            if !out.is_empty() {
                out.push(Line::raw(""));
            }
            out.push(Line::styled(clean(&name), theme.fg(Token::Text)));
        }
        out.extend(progress_entries(view, &items, width, today, theme));
    }
    out
}

/// The group a milestone is listed under: its track, else its run's agent, else `session`.
fn progress_group(p: &Progress) -> String {
    match (p.track.as_deref().map(str::trim).filter(|t| !t.is_empty()), &p.run) {
        (Some(track), _) => track.to_owned(),
        (None, Some(run)) => run.agent.clone(),
        (None, None) => "session".to_owned(),
    }
}

/// One group's milestones, newest first: each with its time, and a day heading for each day when every day shows.
fn progress_entries(
    view: &InboxView,
    items: &[&Progress],
    width: usize,
    today: Date,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut day: Option<Date> = None;
    let mut headed = false;
    for p in items.iter().copied() {
        let this_day = day_of(p.at, view.offset_secs);
        if view.all_days && day != Some(this_day) {
            day = Some(this_day);
            if !out.is_empty() {
                out.push(Line::raw(""));
            }
            headed = true;
            out.push(Line::styled(day_label(this_day, today), theme.fg(Token::Accent)));
        }
        // Seen items keep the plain text colour (dim was hard to read, and showing the list marks them all seen);
        // an unread item is bold with its time in accent.
        let time_token = if p.seen { Token::Muted } else { Token::Accent };
        let text_style = if p.seen {
            theme.fg(Token::Text)
        } else {
            theme.fg(Token::Text).add_modifier(Modifier::BOLD)
        };
        // A blank line between items, but not right under a day heading.
        if !out.is_empty() && !headed {
            out.push(Line::raw(""));
        }
        headed = false;
        let text_width = width.saturating_sub(6).max(1);
        let parts = wrap(&p.text, text_width);
        let last = parts.len().saturating_sub(1);
        let track = p.track.as_deref().filter(|t| !t.trim().is_empty()).map(clean);
        for (i, part) in parts.into_iter().enumerate() {
            let mut spans = if i == 0 {
                vec![
                    Span::styled(clock(p.at, view.offset_secs), theme.fg(time_token)),
                    Span::raw(" "),
                ]
            } else {
                vec![Span::raw("      ")]
            };
            let fits = |part: &str, t: &str| 6 + part.chars().count() + 3 + t.chars().count() <= width;
            let track_here = i == last && track.as_deref().is_some_and(|t| fits(&part, t));
            spans.push(Span::styled(part, text_style));
            if track_here && let Some(t) = track.as_deref() {
                spans.push(Span::styled(format!(" · {t}"), theme.fg(Token::Muted)));
            }
            out.push(text::truncate(&Line::from(spans), width, "…"));
            if i == last
                && !track_here
                && let Some(t) = track.as_deref()
            {
                out.push(text::truncate(
                    &Line::from(vec![
                        Span::raw("      "),
                        Span::styled(t.to_owned(), theme.fg(Token::Muted)),
                    ]),
                    width,
                    "…",
                ));
            }
        }
    }
    out
}

/// The scroll that shows `range` in a body of `height` lines, moving as little as possible from `scroll`; a range taller
/// than the body shows its top.
fn follow(scroll: usize, range: &Range<usize>, height: usize) -> usize {
    if range.len() > height || range.start < scroll {
        range.start
    } else if range.end > scroll + height {
        range.end.saturating_sub(height)
    } else {
        scroll
    }
}

/// A day heading of the progress log: `today`, `yesterday`, else the date.
fn day_label(day: Date, today: Date) -> String {
    if day == today {
        "today".to_owned()
    } else if today.previous_day() == Some(day) {
        "yesterday".to_owned()
    } else {
        format!("{:04}-{:02}-{:02}", day.year(), u8::from(day.month()), day.day())
    }
}
