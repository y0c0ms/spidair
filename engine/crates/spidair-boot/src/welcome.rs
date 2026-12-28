//! The welcome screen, the first frame the boot animation climbs into. A port of `welcomeLayout` and `headerLine` of
//! `extensions/status-line/welcome.ts` and `format.ts`, joined the way `index.ts` joins them: in the nerd tier the spider
//! scene on the left (painted by the caller through the `spider` callback), the header, Usage and the others next to it,
//! and the Resume, Todo and Usage columns below. The unicode and ascii tiers draw no spider: the same sections start at
//! column 0, with no art column.
//!
//! The layout is the static, fully typed one (Node's `typeLayout` at the end of its typing): this renderer has no
//! clock. Colours are the theme tokens of the built-in `spidair-minimal` theme. Below [`WELCOME_MIN_COLS`] the
//! welcome is replaced by the one-line header, as in Node, and the spider gets an empty area.

use std::sync::OnceLock;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::glyph::GlyphTier;
use super::welcome_data::{
    RESUME_SLOTS, UsageSlot, WelcomeData, WelcomeInfo, WelcomeSession, WelcomeTodo, WelcomeUsage,
};
use spidair_theme::{Theme, Token};

/// Below this width the welcome is the one-line header (`WELCOME_MIN_COLS` of welcome.ts).
pub const WELCOME_MIN_COLS: u16 = 56;

/// Width of the spider scene in cells (`SCENE.cols` of `spider.ts`).
const SCENE_COLS: u16 = 34;
/// Height of the spider scene in rows (`SCENE.rows` of `spider.ts`).
const SCENE_ROWS: u16 = 15;
/// The nerd tier's art column: one leading space, then the scene.
const ART_COLS: usize = 1 + SCENE_COLS as usize;
/// From this width the header and Usage sit beside the spider and Resume | Todo | Usage run in three columns.
const WIDE_COLS: usize = 110;
const TODO_ROWS: usize = 6;
const USAGE_LABELS: [&str; 3] = ["5h", "wk", "mo"];
const DOT: &str = "·";

/// One styled run of text: a theme token, bold or not.
#[derive(Clone, Debug, PartialEq)]
struct Seg {
    text: String,
    token: Token,
    bold: bool,
}

type Line = Vec<Seg>;

fn seg(text: impl Into<String>, token: Token) -> Seg {
    Seg {
        text: text.into(),
        token,
        bold: false,
    }
}

fn bold(text: impl Into<String>, token: Token) -> Seg {
    Seg {
        text: text.into(),
        token,
        bold: true,
    }
}

fn dim(text: impl Into<String>) -> Seg {
    seg(text, Token::Dim)
}

/// The built-in `spidair-minimal` theme, parsed once.
fn theme() -> &'static Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    THEME.get_or_init(Theme::default)
}

/// Paints the welcome into `area` of `buf` in the nerd tier, with the spider (see [`render_with`]).
pub fn render(buf: &mut Buffer, area: Rect, data: &WelcomeData, spider: &dyn Fn(&mut Buffer, Rect)) {
    render_with(buf, area, data, GlyphTier::Nerd, spider);
}

/// Paints the welcome into `area` of `buf` in the glyph tier `tier` (the TUI's icon mode, see [`GlyphTier`]). `spider`
/// paints the big spider into the rectangle it is given: 34 by 15 cells right of the margin in the nerd tier, or an
/// empty rectangle when the welcome is the one-line header or the tier draws no mascot (unicode and ascii).
pub fn render_with(
    buf: &mut Buffer,
    area: Rect,
    data: &WelcomeData,
    tier: GlyphTier,
    spider: &dyn Fn(&mut Buffer, Rect),
) {
    let theme = theme();
    if area.width < WELCOME_MIN_COLS {
        spider(buf, Rect::new(area.x, area.y, 0, 0));
        let header = for_tier(&header_line(&data.info.version, usize::from(area.width)), tier);
        draw(buf, area, area.x, area.y, &header, theme);
        return;
    }
    let scene = if tier == GlyphTier::Nerd {
        Rect::new(
            area.x.saturating_add(1),
            area.y,
            area.width.saturating_sub(1).min(SCENE_COLS),
            area.height.min(SCENE_ROWS),
        )
    } else {
        Rect::new(area.x, area.y, 0, 0)
    };
    spider(buf, scene);

    let laid = layout(usize::from(area.width), data, tier);
    let side_x = area.x.saturating_add(u16::try_from(laid.side_x).unwrap_or(u16::MAX));
    for (i, row) in laid.side.iter().enumerate() {
        draw(buf, area, side_x, row_y(area.y, i), &for_tier(row, tier), theme);
    }
    for (i, row) in laid.below.iter().enumerate() {
        draw(
            buf,
            area,
            area.x,
            row_y(area.y, laid.top_rows + i),
            &for_tier(row, tier),
            theme,
        );
    }
}

/// The number of rows [`render`] uses at `width` with `data`: the scene or the side column, then the rows below.
pub fn height_for(width: u16, data: &WelcomeData) -> u16 {
    height_for_with(width, data, GlyphTier::Nerd)
}

/// [`height_for`] in the glyph tier `tier` (the rows of [`render_with`]).
pub fn height_for_with(width: u16, data: &WelcomeData, tier: GlyphTier) -> u16 {
    if width < WELCOME_MIN_COLS {
        return 1;
    }
    let laid = layout(usize::from(width), data, tier);
    u16::try_from(laid.top_rows + laid.below.len()).unwrap_or(u16::MAX)
}

/// `y` plus `i` rows, saturating.
fn row_y(y: u16, i: usize) -> u16 {
    y.saturating_add(u16::try_from(i).unwrap_or(u16::MAX))
}

/// The line in the ascii tier: every character becomes one ASCII character of the same width (`─` a dash, `█` the bar's
/// fill, `░` its gap, `·` and `…` a dot, `—` a dash), and any other non-ASCII character a `?`, so the columns keep their
/// widths and the tier draws nothing but ASCII. The unicode and nerd tiers keep their characters.
fn for_tier(line: &[Seg], tier: GlyphTier) -> Line {
    if tier != GlyphTier::Ascii {
        return line.to_vec();
    }
    line.iter()
        .map(|s| Seg {
            text: s
                .text
                .chars()
                .map(|c| match c {
                    '─' | '—' => '-',
                    '█' => '#',
                    '░' | '·' | '…' => '.',
                    c if c.is_ascii() => c,
                    _ => '?',
                })
                .collect(),
            ..s.clone()
        })
        .collect()
}

/// Writes one line at (`x`, `y`), clipped to `area` and to the buffer.
fn draw(buf: &mut Buffer, area: Rect, x: u16, y: u16, line: &[Seg], theme: &Theme) {
    let right = area.right().min(buf.area.right());
    if y >= area.bottom().min(buf.area.bottom()) || x >= right {
        return;
    }
    let mut x = x;
    for s in line {
        if x >= right {
            break;
        }
        let mut style = Style::new().fg(theme.color(s.token));
        if s.bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        let room = usize::from(right.saturating_sub(x));
        x = buf.set_stringn(x, y, &s.text, room, style).0;
    }
}

/// The header and the sections, laid out for `width` (`welcomeLayout` of welcome.ts): `side` runs at column `side_x`
/// from the top row (right of the art in the nerd tier, column 0 otherwise), and `below` is the full-width rows under
/// the top block, which is `top_rows` tall. All rows are complete.
struct Layout {
    side_x: usize,
    side: Vec<Line>,
    below: Vec<Line>,
    top_rows: usize,
}

/// The layout from its two parts: the side runs drawn only when they fit beside the art (or at column 0), and the top
/// block is the scene's height in the nerd tier, or the side's height when that is taller.
fn finish(width: usize, tier: GlyphTier, side_x: usize, side: Vec<Line>, below: Vec<Line>) -> Layout {
    let side = if width >= side_x + 20 { side } else { Vec::new() };
    let scene_rows = if tier == GlyphTier::Nerd {
        usize::from(SCENE_ROWS)
    } else {
        0
    };
    Layout {
        side_x,
        top_rows: scene_rows.max(side.len()),
        side,
        below,
    }
}

fn layout(width: usize, data: &WelcomeData, tier: GlyphTier) -> Layout {
    let marks = todo_marks(tier);
    let now = data.now_ms;
    let todo_title = data
        .todo
        .as_ref()
        .and_then(Option::as_ref)
        .map(|t| format!("{}/{} done", t.done, t.total));
    let todo = data.todo.as_ref().map(Option::as_ref);

    // The nerd tier's art column and the gap after it; the other tiers start the sections at column 0.
    let wide_gap = 4;
    let wide_side_x = if tier == GlyphTier::Nerd {
        ART_COLS + wide_gap
    } else {
        0
    };

    // Wide: the header from row 1, then the three columns from row 8.
    let cw = (width.saturating_sub(wide_side_x + 1 + 4) / 3).min(34);
    if width >= WIDE_COLS && cw >= 22 {
        let mut side: Vec<Line> = vec![Vec::new()];
        side.extend(
            text_block(&data.info, "  ")
                .into_iter()
                .map(|l| cut(l, width.saturating_sub(wide_side_x))),
        );
        let resume = data
            .sessions
            .as_deref()
            .map(|s| with_rule(rule("Resume", cw, None), resume_rows(s, cw, now)))
            .unwrap_or_default();
        let todo_col = todo
            .map(|t| {
                with_rule(
                    rule("Todo", cw, todo_title.as_deref()),
                    todo_rows(t, cw, TODO_ROWS, marks),
                )
            })
            .unwrap_or_default();
        let usage = data
            .usage
            .as_ref()
            .map(|u| usage_rows(u, cw, cw.saturating_sub(14).min(16), now, false))
            .unwrap_or_default();
        let body = columns(&[(resume, cw), (todo_col, cw), (usage, cw)], 2);
        if !body.is_empty() {
            side.push(Vec::new());
            side.extend(body);
        }
        return finish(width, tier, wide_side_x, side, Vec::new());
    }

    // Narrow: the header from row 0 with Usage under it, beside the scene; Resume | Todo below both.
    let narrow_side_x = if tier == GlyphTier::Nerd { ART_COLS + 3 } else { 0 };
    let rw = width.saturating_sub(narrow_side_x + 1);
    let pad = if rw < 46 { " " } else { "  " };
    let mut side: Vec<Line> = text_block(&data.info, pad).into_iter().map(|l| cut(l, rw)).collect();
    if let Some(u) = data.usage.as_ref().filter(|_| rw >= 26) {
        side.push(Vec::new());
        side.extend(usage_rows(u, rw, rw.saturating_sub(21).clamp(4, 14), now, true));
    }
    let inner = width.saturating_sub(5);
    let half = inner / 2;
    let left = data
        .sessions
        .as_deref()
        .map(|s| with_rule(rule("Resume", half, None), resume_rows(s, half, now)))
        .unwrap_or_default();
    let right = todo
        .map(|t| {
            with_rule(
                rule("Todo", inner.saturating_sub(half), todo_title.as_deref()),
                todo_rows(t, inner.saturating_sub(half), TODO_ROWS, marks),
            )
        })
        .unwrap_or_default();
    let mut below = Vec::new();
    if !left.is_empty() || !right.is_empty() {
        for row in columns(&[(left, half), (right, inner.saturating_sub(half))], 3) {
            let mut line = vec![dim(" ")];
            line.extend(row);
            below.push(line);
        }
    }
    finish(width, tier, narrow_side_x, side, below)
}

/// The header block: the wordmark, a rule, the version and model, the facts, and the hotkey hints.
fn text_block(info: &WelcomeInfo, pad: &str) -> Vec<Line> {
    let sep = format!("{pad}{DOT}{pad}");
    let facts = format!(
        "{}{sep}{}",
        plural(info.extensions, "extension"),
        plural(info.context_files, "context file")
    );
    let mut head = vec![dim(format!("v{}", info.version))];
    if let Some(model) = &info.model {
        head.push(dim(sep.clone()));
        head.push(seg(model.clone(), Token::Muted));
    }
    vec![
        vec![bold("s p i d a i r", Token::Accent)],
        vec![seg("─────────────", Token::Border)],
        head,
        vec![dim(facts)],
        Vec::new(),
        vec![
            seg("/hotkeys", Token::Muted),
            dim(sep.clone()),
            seg("ctrl+l model", Token::Muted),
            dim(sep.clone()),
            seg("esc interrupt", Token::Muted),
            dim(sep.clone()),
            seg("alt+\\ panel", Token::Muted),
            dim(sep),
            seg("alt+1-3 resume", Token::Muted),
        ],
    ]
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// The one-line header shown below [`WELCOME_MIN_COLS`] (`headerLine` of format.ts): the hints drop from the right
/// until the line fits.
fn header_line(version: &str, width: usize) -> Line {
    let hints = ["/hotkeys", "ctrl+l model", "esc interrupt", "alt+\\ panel"];
    let head = vec![bold("spidair", Token::Accent), dim(format!(" v{version}"))];
    for n in (0..=hints.len()).rev() {
        let mut line = head.clone();
        for h in &hints[..n] {
            line.push(dim(format!("  {DOT}  ")));
            line.push(dim(*h));
        }
        if line_width(&line) <= width {
            return line;
        }
    }
    cut(head, width)
}

fn resume_rows(sessions: &[WelcomeSession], w: usize, now: u64) -> Vec<Line> {
    if sessions.is_empty() {
        return vec![vec![dim("no earlier sessions")], vec![dim("(in this folder)")]];
    }
    let mut rows = Vec::new();
    for (i, s) in sessions.iter().take(RESUME_SLOTS).enumerate() {
        // The alt+N key resumes the row (the app's welcome keys, `App::welcome_resume`): the hint is the row's own.
        let hint = format!("alt+{} ", i + 1);
        let title = trunc(&s.title, w.saturating_sub(hint.len()));
        let title = if title.is_empty() {
            "(untitled)".to_owned()
        } else {
            title
        };
        let color = if s.named { Token::Text } else { Token::Muted };
        rows.push(vec![dim(hint), seg(title, color)]);
        let when = age(s.mtime_ms, now);
        let model = s.model.as_deref().unwrap_or("—");
        let room = w.saturating_sub(9 + UnicodeWidthStr::width(when.as_str()));
        rows.push(vec![
            dim(format!("      {when}")),
            dim(format!(" · {}", trunc(model, room))),
        ]);
    }
    rows
}

/// The marks of the todo list, in progress and pending. Nerd keeps the symbols; unicode uses `»` and `·`, which every
/// console font has; ascii uses `>` and `-`.
fn todo_marks(tier: GlyphTier) -> (&'static str, &'static str) {
    match tier {
        GlyphTier::Nerd => ("◐ ", "○ "),
        GlyphTier::Unicode => ("» ", "· "),
        GlyphTier::Ascii => ("> ", "- "),
    }
}

fn todo_rows(todo: Option<&WelcomeTodo>, w: usize, h: usize, marks: (&'static str, &'static str)) -> Vec<Line> {
    let open: &[_] = todo.map_or(&[], |t| t.open.as_slice());
    if open.is_empty() {
        return vec![vec![dim("none open")], vec![dim("(newest session)")]];
    }
    let more = if open.len() > h {
        open.len() - h.saturating_sub(1)
    } else {
        0
    };
    let shown = if more > 0 { &open[..h.saturating_sub(1)] } else { open };
    let mut rows: Vec<Line> = shown
        .iter()
        .map(|it| {
            let (mark, token) = if it.in_progress {
                (marks.0, Token::Accent)
            } else {
                (marks.1, Token::Dim)
            };
            vec![seg(mark, token), seg(trunc(&it.text, w.saturating_sub(2)), Token::Text)]
        })
        .collect();
    if more > 0 {
        rows.push(vec![dim(format!("… {more} more · /todo"))]);
    }
    rows
}

/// The Usage section: the rule with the cache age, then per provider its name and one 5h / wk / mo row with a bar.
/// Full rows (the narrow side) say "rate-limited"; compact ones (the wide column) keep only the first part of the
/// reset time.
fn usage_rows(u: &WelcomeUsage, w: usize, bw: usize, now: u64, full: bool) -> Vec<Line> {
    let cached = match u.fetched_at_ms {
        None => "no cache · /usage".to_owned(),
        Some(t) => format!("cached {}", age(t, now)),
    };
    let mut rows = vec![rule("Usage", w, Some(&cached))];
    if u.providers.is_empty() {
        rows.push(vec![dim("no provider connected")]);
    }
    for p in &u.providers {
        rows.push(vec![seg(trunc(&p.label, w), Token::Muted)]);
        if p.slots.iter().all(Option::is_none) {
            rows.push(vec![dim(trunc(p.note.as_deref().unwrap_or("no data · /usage"), w))]);
            continue;
        }
        for (i, slot) in p.slots.iter().enumerate() {
            let label = dim(format!("{} ", USAGE_LABELS[i]));
            rows.push(match slot {
                None => vec![label, seg("·".repeat(bw), Token::Border), dim("    —")],
                Some(s) => usage_row(label, s, bw, now, full),
            });
        }
    }
    rows
}

fn usage_row(label: Seg, s: &UsageSlot, bw: usize, now: u64, full: bool) -> Line {
    let pct = pct_of(s.pct);
    let filled = (pct as usize * bw + 50) / 100;
    let color = if s.limited || s.pct >= 90.0 {
        Token::Error
    } else if s.pct >= 70.0 {
        Token::Warning
    } else {
        Token::Accent
    };
    let when = if s.limited && full {
        "rate-limited".to_owned()
    } else {
        until(s.resets_at_ms, now, !full)
    };
    let when_token = if s.limited && full { Token::Error } else { Token::Dim };
    vec![
        label,
        seg("█".repeat(filled), color),
        dim("░".repeat(bw.saturating_sub(filled))),
        seg(format!("{pct:>4}%"), color),
        seg(
            if when.is_empty() {
                String::new()
            } else {
                format!(" {when}")
            },
            when_token,
        ),
    ]
}

/// `Math.round` of a usage percentage, clamped to 0..=100.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0..=100 before the cast"
)]
fn pct_of(v: f64) -> u32 {
    v.clamp(0.0, 100.0).round() as u32
}

/// A rule with a title and an optional grey note: `─ Title  note ───────`, `w` cells wide.
fn rule(title: &str, w: usize, extra: Option<&str>) -> Line {
    let mut line = vec![seg("─ ", Token::Border), bold(title, Token::Muted)];
    // The two-cell gap and the space before the fill are kept, so the note is cut to the room after the title.
    let room = w.saturating_sub(line_width(&line) + 3);
    if let Some(note) = extra.filter(|_| room > 0) {
        let shown = trunc(note, room);
        if !shown.is_empty() {
            line.push(dim(format!("  {shown}")));
        }
    }
    line.push(dim(" "));
    let used = line_width(&line);
    if used < w {
        line.push(seg("─".repeat(w.saturating_sub(used)), Token::Border));
    }
    fit(&line, w)
}

/// The rule line followed by its rows, as one column.
fn with_rule(rule_line: Line, rows: Vec<Line>) -> Vec<Line> {
    let mut out = vec![rule_line];
    out.extend(rows);
    out
}

/// Columns side by side: each cut or padded to its width, `gap` spaces apart, trailing blanks dropped.
fn columns(cols: &[(Vec<Line>, usize)], gap: usize) -> Vec<Line> {
    let n = cols.iter().map(|(rows, _)| rows.len()).max().unwrap_or(0);
    (0..n)
        .map(|r| {
            let mut line = Vec::new();
            for (i, (rows, w)) in cols.iter().enumerate() {
                if i > 0 {
                    line.push(dim(" ".repeat(gap)));
                }
                let row: &[Seg] = rows.get(r).map_or(&[], Vec::as_slice);
                line.extend(fit(row, *w));
            }
            trim_end(line)
        })
        .collect()
}

/// The line cut or padded (with dim spaces) to exactly `n` cells.
fn fit(line: &[Seg], n: usize) -> Line {
    let mut out = Vec::new();
    let mut left = n;
    for s in line {
        if left == 0 {
            break;
        }
        let w = UnicodeWidthStr::width(s.text.as_str());
        if w <= left {
            out.push(s.clone());
            left -= w;
        } else {
            let cut_text = trunc(&s.text, left);
            left = left.saturating_sub(UnicodeWidthStr::width(cut_text.as_str()));
            out.push(Seg {
                text: cut_text,
                ..s.clone()
            });
            break;
        }
    }
    if left > 0 {
        out.push(dim(" ".repeat(left)));
    }
    out
}

fn trim_end(mut line: Line) -> Line {
    while line.last().is_some_and(|s| s.text.trim().is_empty()) {
        line.pop();
    }
    line
}

/// The line cut to its first `n` cells.
fn cut(line: Line, n: usize) -> Line {
    let mut out = Vec::new();
    let mut left = n;
    for s in line {
        if left == 0 {
            break;
        }
        // Measured as the whole piece, the way `fit` and the rows' widths measure it: a control character is 0 cells
        // alone but can count with the character after it.
        let mut piece = String::new();
        for ch in s.text.chars() {
            piece.push(ch);
            if UnicodeWidthStr::width(piece.as_str()) > left {
                piece.pop();
                break;
            }
        }
        left -= UnicodeWidthStr::width(piece.as_str());
        if !piece.is_empty() {
            out.push(Seg { text: piece, ..s });
        }
    }
    out
}

fn line_width(line: &[Seg]) -> usize {
    line.iter().map(|s| UnicodeWidthStr::width(s.text.as_str())).sum()
}

/// The text flattened (whitespace runs become one space) and cut to `n` cells, with `…` when cut.
fn trunc(s: &str, n: usize) -> String {
    if n == 0 {
        return String::new();
    }
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if UnicodeWidthStr::width(flat.as_str()) <= n {
        return flat;
    }
    let mut out = String::new();
    for ch in flat.chars() {
        out.push(ch);
        // Measured as the whole string, the same way `fit` measures the cut: a per-character sum can differ (U+FE0F
        // after an emoji is 0 cells alone and 2 with its base), and the cut must never be wider than `n`.
        if UnicodeWidthStr::width(format!("{out}…").as_str()) > n {
            out.pop();
            break;
        }
    }
    out.push('…');
    out
}

/// Time since `ms`: `now`, `5m`, `3h`, `2d`.
fn age(ms: u64, now: u64) -> String {
    let m = now.saturating_sub(ms) / 60_000;
    if m < 1 {
        return "now".to_owned();
    }
    if m < 60 {
        return format!("{m}m");
    }
    let h = m / 60;
    if h < 24 {
        return format!("{h}h");
    }
    format!("{}d", h / 24)
}

/// Time to a reset: `6d 15h`, `4h 36m`, `5m`; `compact` keeps the first part. `reset` once it has passed, empty when
/// unknown.
fn until(at_ms: Option<u64>, now: u64, compact: bool) -> String {
    let Some(at) = at_ms else {
        return String::new();
    };
    if at <= now {
        return "reset".to_owned();
    }
    let s = at.saturating_sub(now) / 1000;
    let (m, h) = (s / 60, s / 3600);
    let d = h / 24;
    let full = if d > 0 {
        format!("{d}d {}h", h % 24)
    } else if h > 0 {
        format!("{h}h {}m", m % 60)
    } else {
        format!("{m}m")
    };
    if compact {
        full.split(' ').next().unwrap_or_default().to_owned()
    } else {
        full
    }
}

#[cfg(test)]
mod hostile {
    use proptest::prelude::*;
    use spidair_testkit::hostile::{cases, hostile_text};

    use super::*;
    use crate::welcome_data::{TodoItem, UsageSlot, WelcomeProvider, WelcomeTodo, WelcomeUsage};

    const NOW: u64 = 1_800_000_000_000;

    /// Every text field of the screen holds `t`, so each row is built from the hostile string.
    fn data(t: &str, sessions: usize) -> WelcomeData {
        let session = |i: usize| WelcomeSession {
            id: format!("id-{i}"),
            title: format!("{i} {t}"),
            named: i.is_multiple_of(2),
            model: Some(t.to_owned()),
            mtime_ms: NOW - 600_000 * i as u64,
        };
        WelcomeData {
            info: WelcomeInfo {
                version: t.to_owned(),
                model: Some(t.to_owned()),
                extensions: 2,
                context_files: 1,
            },
            now_ms: NOW,
            sessions: Some((0..sessions).map(session).collect()),
            todo: Some(Some(WelcomeTodo {
                done: 1,
                total: 3,
                open: vec![
                    TodoItem {
                        text: t.to_owned(),
                        in_progress: true,
                    },
                    TodoItem {
                        text: format!("{t}{t}"),
                        in_progress: false,
                    },
                ],
            })),
            usage: Some(WelcomeUsage {
                fetched_at_ms: Some(NOW - 60_000),
                providers: vec![WelcomeProvider {
                    label: t.to_owned(),
                    slots: [
                        Some(UsageSlot {
                            pct: 42.0,
                            resets_at_ms: Some(NOW + 3_600_000),
                            limited: false,
                        }),
                        None,
                        None,
                    ],
                    note: Some(t.to_owned()),
                }],
            }),
        }
    }

    proptest! {
        #![proptest_config(cases())]

        /// `trunc` never returns more cells than asked, for any text and width.
        #[test]
        fn trunc_fits_the_room(text in hostile_text(), n in 0usize..80) {
            prop_assert!(UnicodeWidthStr::width(trunc(&text, n).as_str()) <= n);
        }

        /// `fit` pads or cuts every line to exactly the width: no underflow, no overlong line.
        #[test]
        fn fit_is_exactly_the_width(parts in prop::collection::vec(hostile_text(), 0..6), n in 0usize..120) {
            let line: Line = parts.iter().map(|p| seg(p.as_str(), Token::Text)).collect();
            prop_assert_eq!(line_width(&fit(&line, n)), n);
        }

        /// `cut` keeps at most the first `n` cells of a line.
        #[test]
        fn cut_fits_the_room(parts in prop::collection::vec(hostile_text(), 0..6), n in 0usize..120) {
            let line: Line = parts.iter().map(|p| seg(p.as_str(), Token::Text)).collect();
            prop_assert!(line_width(&cut(line, n)) <= n);
        }

        /// Columns side by side never add up to more than their widths and gaps.
        #[test]
        fn columns_fit_their_widths(
            a in prop::collection::vec(hostile_text(), 0..4),
            b in prop::collection::vec(hostile_text(), 0..4),
            wa in 0usize..60,
            wb in 0usize..60,
            gap in 0usize..4,
        ) {
            let rows = |v: &[String]| v.iter().map(|t| vec![seg(t.as_str(), Token::Text)]).collect::<Vec<Line>>();
            for row in columns(&[(rows(&a), wa), (rows(&b), wb)], gap) {
                prop_assert!(line_width(&row) <= wa + wb + gap);
            }
        }

        /// The layout at every width the screen uses it (from [`WELCOME_MIN_COLS`]) in every tier: the rows below the scene
        /// are at most the width, the rows beside it at most the room left after the art and the gap (the whole width
        /// without the art). Narrower, the screen is the one-line header, which must fit too.
        #[test]
        fn layout_rows_fit_the_width(t in hostile_text(), sessions in 0usize..=4, width in 0usize..=200) {
            prop_assert!(line_width(&header_line(&t, width)) <= width, "header wider than {width}");
            if width < usize::from(WELCOME_MIN_COLS) {
                return Ok(());
            }
            for tier in [GlyphTier::Nerd, GlyphTier::Unicode, GlyphTier::Ascii] {
                let laid = layout(width, &data(&t, sessions), tier);
                for row in &laid.below {
                    prop_assert!(line_width(row) <= width, "below row {} > {width}", line_width(row));
                }
                let beside = width.saturating_sub(laid.side_x);
                for row in &laid.side {
                    prop_assert!(line_width(row) <= beside, "side row {} > {beside}", line_width(row));
                }
            }
        }

        /// The drawn screen at any width and height (1..=60) never panics, with the hostile data.
        #[test]
        fn render_and_height_do_not_panic(t in hostile_text(), sessions in 0usize..=4, width in 0u16..=200, height in 1u16..=60) {
            let d = data(&t, sessions);
            let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
            render(&mut buf, Rect::new(0, 0, width, height), &d, &|_, _| {});
            let _ = height_for(width, &d);
        }
    }

    fn paint(d: &WelcomeData, width: u16, height: u16) -> Buffer {
        let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
        render(&mut buf, Rect::new(0, 0, width, height), d, &|_, _| {});
        buf
    }

    /// Draws `d` at every width from 0 to 200 and every height from 1 to 60.
    fn paint_every_size(d: &WelcomeData) {
        for width in 0_u16..=200 {
            for height in 1_u16..=60 {
                paint(d, width, height);
            }
        }
    }

    /// Every width from 0 to 200 and every height from 1 to 60, once, with one hostile title and text that carry the
    /// classes that broke the screen: a variation-selector emoji, guillemets, CJK, fullwidth letters and a path.
    #[test]
    fn every_size_paints_the_hostile_corpus() {
        let corpus = data("»rename 🎟\u{FE0F} 中文 ｆｕｌｌ a/b", 3);
        paint_every_size(&corpus);
        let painted = paint(&corpus, 200, 60);
        let wide: String = painted.content.iter().map(ratatui::buffer::Cell::symbol).collect();
        for part in ["»rename", "中", "ｆ"] {
            assert!(wide.contains(part), "{part} is not on the screen: {wide}");
        }
    }
}
