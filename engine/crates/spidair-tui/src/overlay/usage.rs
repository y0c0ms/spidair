//! The `/usage` popup: a section per connected provider with a row per quota window, its balance, notes and errors. The
//! host reads the quotas and hands over finished texts ([`UsageProvider`]); the panel only lays them out, so nothing here
//! fetches or reads a clock. It closes with Esc, Enter or `q` and scrolls when the screen is too low for all of it.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::{Panel, PanelOutcome};
use crate::component::{Component, Handled};
use crate::panel::wheel::Wheel;
use crate::theme::{Theme, Token};

/// Columns the popup takes, where the screen has them.
const WIDTH: u16 = 84;
/// Rows the frame adds around the body: two of border, the title, its rule, the hint's rule and the hint.
const FRAME_ROWS: u16 = 6;
/// Columns of the longest bar, and of the shortest that still says anything.
const MAX_BAR: usize = 30;
const MIN_BAR: usize = 5;
/// Columns of the share after a bar: `  42%`.
const SHARE: usize = 5;

/// One quota window of a provider, as the popup shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageRow {
    /// "5h window", "Weekly", a model family or a model id.
    pub label: String,
    /// The used share, 0 to 100.
    pub percent: u8,
    /// The time to the reset ("2h 14m", "<1m"), when the provider names it.
    pub reset: Option<String>,
    /// "3/50 rem", "rate-limited".
    pub detail: Option<String>,
}

/// One connected provider, as the popup shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageProvider {
    /// The provider's display name.
    pub label: String,
    /// How old the figures are ("5m ago") when they come from the cache.
    pub cached: Option<String>,
    /// Money left or spent.
    pub balance: Option<String>,
    /// The quota windows, in the provider's order.
    pub windows: Vec<UsageRow>,
    /// A hint that is not an error.
    pub note: Option<String>,
    /// Why there are no figures at all.
    pub error: Option<String>,
    /// Why the cached figures could not be refreshed.
    pub refresh_error: Option<String>,
}

/// The characters of the popup that the ascii glyph set replaces.
struct Marks {
    full: &'static str,
    empty: &'static str,
    rule: &'static str,
    warn: &'static str,
    failed: &'static str,
    scroll_hint: &'static str,
}

const UNICODE: Marks = Marks {
    full: "▄",
    empty: "▄",
    rule: "─",
    warn: "⚠",
    failed: "✕",
    scroll_hint: "↑↓ / wheel scroll · esc close",
};

const ASCII: Marks = Marks {
    full: "=",
    empty: "-",
    rule: "-",
    warn: "!",
    failed: "x",
    scroll_hint: "up/down/wheel scroll, esc close",
};

/// A run of one colour in a row.
struct Part {
    text: String,
    token: Token,
    bold: bool,
}

fn part(text: impl Into<String>, token: Token) -> Part {
    Part {
        text: text.into(),
        token,
        bold: false,
    }
}

impl Part {
    fn span(&self, theme: &Theme) -> Span<'_> {
        let style = theme.fg(self.token);
        Span::styled(self.text.as_str(), if self.bold { style.bold() } else { style })
    }
}

type Row = Vec<Part>;

/// The popup's state: what it shows and how far it is scrolled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsagePanel {
    providers: Vec<UsageProvider>,
    ascii: bool,
    wheel: Wheel,
    top: usize,
    /// Rows of the body and of the whole text at the last draw.
    shown: usize,
    total: usize,
    outcome: Option<PanelOutcome>,
}

impl UsagePanel {
    /// The popup over `providers`, drawn with ascii characters when `ascii`.
    pub fn new(providers: Vec<UsageProvider>, ascii: bool) -> Self {
        Self {
            providers,
            ascii,
            wheel: Wheel { lines: 3, rows: 3 },
            top: 0,
            shown: 0,
            total: 0,
            outcome: None,
        }
    }

    /// The wheel steps of the list (`panel.wheelRows`).
    pub fn set_wheel(&mut self, wheel: Wheel) {
        self.wheel = wheel;
    }

    /// Centred, as high as its content and never higher than `area`.
    pub(super) fn rect(&self, area: Rect) -> Rect {
        let width = area.width.min(WIDTH);
        let room = usize::from(area.height.saturating_sub(FRAME_ROWS));
        let rows = self.rows(usize::from(width.saturating_sub(4)), room).len();
        let height = u16::try_from(rows)
            .unwrap_or(u16::MAX)
            .saturating_add(FRAME_ROWS)
            .min(area.height);
        Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        )
    }

    pub(super) fn is_ascii(&self) -> bool {
        self.ascii
    }

    fn marks(&self) -> &'static Marks {
        if self.ascii { &ASCII } else { &UNICODE }
    }

    /// The text `w` columns wide. The blank rows between providers go when they do not fit in `room` rows.
    fn rows(&self, w: usize, room: usize) -> Vec<Row> {
        let spaced = self.sections(w, true);
        if spaced.len() <= room {
            spaced
        } else {
            self.sections(w, false)
        }
    }

    fn sections(&self, w: usize, gaps: bool) -> Vec<Row> {
        let marks = self.marks();
        let columns = Columns::of(&self.providers, w);
        let mut out: Vec<Row> = Vec::new();
        for p in &self.providers {
            if gaps && !out.is_empty() {
                out.push(Vec::new());
            }
            out.push(heading(p, w, marks));
            if let Some(balance) = &p.balance {
                out.extend(said(balance, w, 2, Token::Text));
            }
            for row in &p.windows {
                columns.window(row, w, marks, &mut out);
            }
            if let Some(note) = &p.note {
                out.extend(said(note, w, 2, Token::Muted));
            }
            if let Some(error) = &p.error {
                out.extend(said(&format!("{} {error}", marks.failed), w, 2, Token::Error));
            }
            if let Some(error) = &p.refresh_error {
                let text = format!("{} live refresh failed: {error}", marks.warn);
                out.extend(said(&text, w, 2, Token::Warning));
            }
        }
        out
    }

    fn scroll_by(&mut self, delta: isize) {
        let last = self.total.saturating_sub(self.shown);
        self.top = self.top.saturating_add_signed(delta).min(last);
    }

    fn cut(&self) -> bool {
        self.total > self.shown
    }
}

/// The widths the window rows share, so their bars and figures line up.
struct Columns {
    label: usize,
    reset: usize,
    bar: usize,
    /// The label stands on a row of its own: the screen is too narrow for a bar beside it.
    stacked: bool,
    /// A detail stands at the end of its window's row, not below it.
    detail_beside: bool,
}

impl Columns {
    fn of(providers: &[UsageProvider], w: usize) -> Self {
        let windows = || providers.iter().flat_map(|p| &p.windows);
        let widest =
            |f: fn(&UsageRow) -> Option<&String>| windows().filter_map(f).map(|s| s.width()).max().unwrap_or(0);
        // A model id can be long: past this the label stands on a row of its own.
        let label = widest(|row| Some(&row.label)).min((w * 2 / 5).max(11));
        let reset = widest(|row| row.reset.as_ref());
        let detail = widest(|row| row.detail.as_ref());
        let figures = SHARE + if reset > 0 { 2 + reset } else { 0 };
        let fixed = 2 + label + 2 + figures;
        let detail_beside = detail > 0 && w >= fixed + detail + 2 + MIN_BAR;
        let spare = w.saturating_sub(fixed + if detail_beside { detail + 2 } else { 0 });
        let stacked = spare < MIN_BAR;
        let bar = if stacked { w.saturating_sub(4 + figures) } else { spare }.min(MAX_BAR);
        Self {
            label,
            reset,
            bar,
            stacked,
            detail_beside,
        }
    }

    fn window(&self, window: &UsageRow, w: usize, marks: &Marks, out: &mut Vec<Row>) {
        let token = match window.percent {
            90.. => Token::Error,
            70..=89 => Token::Warning,
            _ => Token::Accent,
        };
        let detail_token = if window.detail.as_deref() == Some("rate-limited") {
            Token::Error
        } else {
            Token::Muted
        };
        let mut row = if self.stacked || window.label.width() > self.label {
            out.extend(said(&window.label, w, 2, Token::Muted));
            let indent = if self.stacked { 4 } else { self.label + 4 };
            vec![part(" ".repeat(indent), Token::Muted)]
        } else {
            let pad = " ".repeat(self.label - window.label.width());
            vec![part(format!("  {}{pad}  ", window.label), Token::Muted)]
        };
        let bar = self.bar;
        let filled = match window.percent {
            0 => 0,
            100.. => bar,
            pct => ((usize::from(pct) * bar + 50) / 100).clamp(1, bar.saturating_sub(1).max(1)),
        }
        .min(bar);
        row.push(part(marks.full.repeat(filled), token));
        row.push(part(marks.empty.repeat(bar - filled), Token::BorderMuted));
        row.push(part(format!("{:>4}%", window.percent), token));
        if self.reset > 0 {
            let reset = window.reset.as_deref().unwrap_or_default();
            row.push(part(format!("  {reset:<0$}", self.reset), Token::Muted));
        }
        match &window.detail {
            Some(detail) if self.detail_beside => {
                row.push(part(format!("  {detail}"), detail_token));
                out.push(row);
            }
            Some(detail) => {
                out.push(row);
                out.extend(said(detail, w, 4, detail_token));
            }
            None => out.push(row),
        }
    }
}

/// `─ Anthropic ───── cached 5m ago`: the age at the right end, where it fits.
fn heading(p: &UsageProvider, w: usize, marks: &Marks) -> Row {
    let room = w.saturating_sub(3);
    let name = crate::text::truncate(&Line::raw(p.label.clone()), room, "...").to_string();
    let age = p.cached.as_ref().map(|age| format!(" cached {age}"));
    let age = age.filter(|age| name.width() + age.width() <= room).unwrap_or_default();
    let fill = room.saturating_sub(name.width() + age.width());
    vec![
        part(format!("{} ", marks.rule), Token::BorderAccent),
        Part {
            text: name,
            token: Token::Text,
            bold: true,
        },
        part(format!(" {}", marks.rule.repeat(fill)), Token::BorderMuted),
        part(age, Token::Muted),
    ]
}

/// `text` wrapped to `w` columns and indented by `indent`.
fn said(text: &str, w: usize, indent: usize, token: Token) -> Vec<Row> {
    let columns = w.saturating_sub(indent).max(1);
    text.lines()
        .flat_map(|line| crate::markdown::wrap(&[Span::raw(line.to_owned())], columns))
        .map(|row| {
            let text: String = row.iter().map(|span| span.content.as_ref()).collect();
            vec![part(format!("{:indent$}{text}", ""), token)]
        })
        .collect()
}

impl Component for UsagePanel {
    fn height(&mut self, width: u16) -> u16 {
        u16::try_from(self.rows(usize::from(width), usize::MAX).len()).unwrap_or(u16::MAX)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let rows = self.rows(usize::from(area.width), usize::from(area.height));
        self.shown = usize::from(area.height);
        self.total = rows.len();
        self.scroll_by(0);
        for (y, row) in (area.y..area.bottom()).zip(rows.iter().skip(self.top)) {
            let spans: Vec<Span<'_>> = row.iter().map(|part| part.span(theme)).collect();
            buf.set_line(area.x, y, &Line::from(spans), area.width);
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        let page = isize::try_from(self.shown.max(1)).unwrap_or(isize::MAX);
        match key.code {
            KeyCode::Esc | KeyCode::Enter => self.outcome = Some(PanelOutcome::Close),
            KeyCode::Char('q') if key.modifiers == KeyModifiers::NONE => self.outcome = Some(PanelOutcome::Close),
            KeyCode::Up => self.scroll_by(-1),
            KeyCode::Down => self.scroll_by(1),
            KeyCode::PageUp => self.scroll_by(-page),
            KeyCode::PageDown => self.scroll_by(page),
            KeyCode::Home => self.scroll_by(isize::MIN),
            KeyCode::End => self.scroll_by(isize::MAX),
            _ => {}
        }
        Handled::Consumed
    }

    fn handle_mouse(&mut self, event: MouseEvent) -> Handled {
        match event.kind {
            MouseEventKind::ScrollUp => self.scroll_by(-isize::from(self.wheel.rows)),
            MouseEventKind::ScrollDown => self.scroll_by(isize::from(self.wheel.rows)),
            _ => {}
        }
        Handled::Consumed
    }
}

impl Panel for UsagePanel {
    fn title(&self) -> String {
        "Provider Usage".to_owned()
    }

    fn title_right(&self) -> String {
        if !self.cut() {
            return String::new();
        }
        let end = (self.top + self.shown).min(self.total);
        format!("{}-{}/{}", self.top + 1, end, self.total)
    }

    fn hint(&self) -> String {
        if self.cut() {
            self.marks().scroll_hint.to_owned()
        } else {
            "esc close".to_owned()
        }
    }

    fn take_outcome(&mut self) -> Option<PanelOutcome> {
        self.outcome.take()
    }
}

#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
