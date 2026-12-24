//! What extensions and the app show around the editor, after Pi's `setWidget`, `setHeader`, `setWorkingMessage`
//! and `notify`. Above the editor, top to bottom: notifications, the working indicator, the widgets placed above.
//! Below it: the widgets placed below. The header slot sits at the top of the screen.
//!
//! No threads or timers: the app passes the current [`Instant`] in, asks [`Widgets::next_deadline`] how long it may
//! sleep (`None` when nothing moves or expires) and calls [`Widgets::tick`] then.

use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use spidair_anim::{AnimId, AnimationWidget, Ticker, WorkingIndicator};
use unicode_width::UnicodeWidthStr;

use crate::theme::{Theme, Token};

/// How long a notification stays. An error stays longer: until a key is pressed after this time (see [`Widgets::key_pressed`]).
pub const NOTIFY_TTL: Duration = Duration::from_secs(4);
/// Pi's cap on the lines of one widget; more are cut and marked.
const MAX_WIDGET_LINES: usize = 10;
/// Notifications shown at once; older ones go first.
const MAX_NOTES: usize = 3;
/// Most rows one error takes; the rest is cut.
const MAX_ERROR_ROWS: usize = 5;

/// Where a widget goes (Pi `placement`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Between the transcript and the editor (Pi's default).
    AboveEditor,
    /// Between the editor and the footer.
    BelowEditor,
}

/// Kind of a notification (Pi `notify(message, type)`); sets its color and prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Muted text.
    Info,
    /// `Warning: ` in the warning color.
    Warning,
    /// `Error: ` in the error color, wrapped, and shown until a key is pressed: nobody may be looking when it comes.
    Error,
}

struct Note {
    level: Level,
    text: String,
    until: Instant,
}

/// A keyed widget: its lines (at most [`MAX_WIDGET_LINES`]) and whether more were cut.
struct Slot {
    key: String,
    lines: Vec<Line<'static>>,
    cut: bool,
}

/// The widget slots, the working indicator and the notifications.
pub struct Widgets {
    above: Vec<Slot>,
    below: Vec<Slot>,
    header: Option<Vec<Line<'static>>>,
    notes: Vec<Note>,
    ticker: Ticker,
    working: Option<AnimId>,
    /// Spinner, message and highlight colors of the working indicator.
    working_style: (Style, Style, Color),
}

impl Widgets {
    /// Empty slots; the working indicator takes its colors from `theme` (spinner accent, message muted).
    pub fn new(theme: &Theme) -> Self {
        Self {
            above: Vec::new(),
            below: Vec::new(),
            header: None,
            notes: Vec::new(),
            ticker: Ticker::new(),
            working: None,
            working_style: working_style(theme),
        }
    }

    /// Refreshes the colours of the working indicator after the theme changed (see `App::set_theme`).
    pub fn set_theme(&mut self, theme: &Theme) {
        self.working_style = working_style(theme);
    }

    /// Sets the widget `key` to `lines` at `placement`, or removes it (`None`). A replaced widget moves to the end of
    /// its slot, as in Pi.
    pub fn set_widget(&mut self, key: &str, lines: Option<Vec<Line<'static>>>, placement: Placement) {
        self.put(key, lines, placement, MAX_WIDGET_LINES);
    }

    /// Like [`Widgets::set_widget`], without the line cap: every line is shown. For the queue, whose lines are the
    /// messages the agent has not read yet (a cut would hide the last of them).
    pub fn set_uncapped_widget(&mut self, key: &str, lines: Option<Vec<Line<'static>>>, placement: Placement) {
        self.put(key, lines, placement, usize::MAX);
    }

    fn put(&mut self, key: &str, lines: Option<Vec<Line<'static>>>, placement: Placement, cap: usize) {
        self.above.retain(|s| s.key != key);
        self.below.retain(|s| s.key != key);
        let Some(mut lines) = lines else { return };
        let cut = lines.len() > cap;
        lines.truncate(cap);
        let slot = Slot {
            key: key.to_owned(),
            lines,
            cut,
        };
        match placement {
            Placement::AboveEditor => self.above.push(slot),
            Placement::BelowEditor => self.below.push(slot),
        }
    }

    /// Replaces the header (Pi `setHeader`); `None` removes it.
    pub fn set_header(&mut self, lines: Option<Vec<Line<'static>>>) {
        self.header = lines;
    }

    /// Rows of the header.
    pub fn header_height(&self) -> u16 {
        self.header.as_ref().map_or(0, |l| rows(l.len()))
    }

    /// Draws the header into `area`.
    pub fn render_header(&self, area: Rect, buf: &mut Buffer) {
        draw(self.header.iter().flatten(), area, buf);
    }

    /// Shows the working indicator with `message`, changes its message, or hides it (`None`).
    pub fn set_working(&mut self, message: Option<String>, now: Instant) {
        match (message, self.working) {
            (None, Some(id)) => {
                self.ticker.remove(id);
                self.working = None;
            }
            (None, None) => {}
            (Some(msg), Some(id)) => {
                let width = msg.width() + 2;
                if let Some(w) = self.ticker.get_mut::<WorkingIndicator>(id) {
                    w.set_message(msg);
                }
                self.ticker.resize(id, width, 1, now);
            }
            (Some(msg), None) => {
                let (spinner, text, highlight) = self.working_style;
                let width = msg.width() + 2;
                let anim = WorkingIndicator::new(msg, spinner, text, highlight);
                self.working = Some(self.ticker.add(anim, width, 1, now));
            }
        }
    }

    /// Shows `text` for [`NOTIFY_TTL`] from `now`.
    pub fn notify(&mut self, text: impl Into<String>, level: Level, now: Instant) {
        let text = text.into().split_whitespace().collect::<Vec<_>>().join(" ");
        self.notes.push(Note {
            level,
            text,
            until: now + NOTIFY_TTL,
        });
        if self.notes.len() > MAX_NOTES {
            // The oldest that is not an error: later news must not push an unread error out.
            let oldest = self.notes.iter().position(|n| n.level != Level::Error).unwrap_or(0);
            self.notes.remove(oldest);
        }
    }

    /// A key was pressed: someone is there, so the errors that have been shown for [`NOTIFY_TTL`] go.
    pub fn key_pressed(&mut self, now: Instant) {
        self.notes.retain(|n| n.until > now);
    }

    /// When [`tick`](Self::tick) should run next: the next animation frame or notification expiry. `None` when idle.
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let expiry = self.notes.iter().filter(|n| n.level != Level::Error);
        let expiry = expiry.map(|n| n.until.max(now)).min();
        match (self.ticker.next_deadline(now), expiry) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Advances the working indicator and drops expired notifications. `true` when something changed (redraw).
    pub fn tick(&mut self, now: Instant) -> bool {
        let animated = self.ticker.tick(now);
        let before = self.notes.len();
        self.notes.retain(|n| n.level == Level::Error || n.until > now);
        animated || self.notes.len() != before
    }

    /// Rows wanted above the editor at `width` columns (errors are wrapped, other lines are cut).
    pub fn height_above(&self, width: u16) -> u16 {
        let notes: usize = self.notes.iter().map(|n| note_rows(n, width).len()).sum();
        rows(notes + usize::from(self.working.is_some()) + slot_rows(&self.above))
    }

    /// Rows wanted below the editor.
    pub fn height_below(&self, _width: u16) -> u16 {
        rows(slot_rows(&self.below))
    }

    /// Draws notifications, working indicator and the widgets above the editor into `area`.
    pub fn render_above(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let mut area = area;
        let notes: Vec<Line<'static>> = (self.notes.iter())
            .flat_map(|n| {
                let style = theme.fg(note_kind(n.level).1);
                note_rows(n, area.width)
                    .into_iter()
                    .map(move |row| Line::styled(row, style))
            })
            .collect();
        area = draw(&notes, area, buf);
        if let Some(frame) = self.working.and_then(|id| self.ticker.frame(id))
            && area.height > 0
        {
            let row = Rect::new(area.x + 1, area.y, area.width.saturating_sub(1), 1);
            AnimationWidget::new(frame).render(row, buf);
            area = Rect {
                y: area.y + 1,
                height: area.height - 1,
                ..area
            };
        }
        draw(&slot_lines(&self.above, theme), area, buf);
    }

    /// Draws the widgets below the editor into `area`.
    pub fn render_below(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        draw(&slot_lines(&self.below, theme), area, buf);
    }
}

fn rows(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}

fn slot_rows(slots: &[Slot]) -> usize {
    slots.iter().map(|s| s.lines.len() + usize::from(s.cut)).sum()
}

fn slot_lines(slots: &[Slot], theme: &Theme) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for s in slots {
        out.extend(s.lines.iter().cloned());
        if s.cut {
            out.push(Line::styled("... (widget truncated)", theme.fg(Token::Muted)));
        }
    }
    out
}

/// The prefix and the colour of a notification.
fn note_kind(level: Level) -> (&'static str, Token) {
    match level {
        Level::Info => ("", Token::Muted),
        Level::Warning => ("Warning: ", Token::Warning),
        Level::Error => ("Error: ", Token::Error),
    }
}

/// The rows of a notification in an area of `width` columns: an error wraps (its instruction is often at the end), at most
/// [`MAX_ERROR_ROWS`] rows; the others take one row, which the area cuts.
fn note_rows(n: &Note, width: u16) -> Vec<String> {
    let text = format!("{}{}", note_kind(n.level).0, n.text);
    if n.level != Level::Error {
        return vec![text];
    }
    // One column of padding on each side, as `draw` leaves on the left.
    let width = usize::from(width.saturating_sub(2)).max(1);
    let mut rows: Vec<String> = crate::markdown::wrap(&[Span::raw(text)], width)
        .into_iter()
        .map(|row| row.iter().map(|span| span.content.as_ref()).collect())
        .collect();
    if rows.len() > MAX_ERROR_ROWS {
        rows.truncate(MAX_ERROR_ROWS);
        if let Some(last) = rows.last_mut() {
            *last = last
                .chars()
                .take(width.saturating_sub(4))
                .chain(" ...".chars())
                .collect();
        }
    }
    rows
}

/// Draws `lines` with Pi's one column of padding from the top of `area`; returns the area left below them.
fn draw<'a>(lines: impl IntoIterator<Item = &'a Line<'static>>, area: Rect, buf: &mut Buffer) -> Rect {
    let mut area = area;
    for line in lines {
        if area.height == 0 {
            break;
        }
        buf.set_line(area.x + 1, area.y, line, area.width.saturating_sub(1));
        area = Rect {
            y: area.y + 1,
            height: area.height - 1,
            ..area
        };
    }
    area
}

/// The working indicator's (spinner, message, highlight) colours of `theme`.
fn working_style(theme: &Theme) -> (Style, Style, Color) {
    (
        theme.fg(Token::Accent),
        theme.fg(Token::Muted),
        theme.color(Token::Text),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn idle_has_no_deadline() {
        let w = Widgets::new(&Theme::default());
        let now = Instant::now();
        assert_eq!(w.next_deadline(now), None);
        assert_eq!(w.height_above(80), 0);
        assert_eq!(w.height_below(80), 0);
        assert_eq!(w.header_height(), 0);
    }

    #[test]
    fn notifications_expire() {
        let mut w = Widgets::new(&Theme::default());
        let t0 = Instant::now();
        w.notify("one", Level::Info, t0);
        w.notify("two\nlines", Level::Error, t0 + ms(1000));
        assert_eq!(w.notes[1].text, "two lines");
        assert_eq!(w.next_deadline(t0), Some(t0 + NOTIFY_TTL));
        assert_eq!(w.height_above(80), 2);
        assert!(!w.tick(t0 + ms(3999)));
        assert!(w.tick(t0 + NOTIFY_TTL));
        assert_eq!(w.height_above(80), 1);
        assert_eq!(
            w.next_deadline(t0 + NOTIFY_TTL),
            None,
            "an error waits for a key, not for a time"
        );
        w.key_pressed(t0 + ms(6000));
        assert_eq!(w.next_deadline(t0 + ms(6000)), None);
        for i in 0..5 {
            w.notify(format!("n{i}"), Level::Warning, t0);
        }
        assert_eq!(w.notes.len(), MAX_NOTES);
        assert_eq!(w.notes[0].text, "n2");
    }

    /// The lost session of 2026-12-21: its only warning was cut before the instruction, and gone after 4 seconds.
    #[test]
    fn an_error_is_wrapped_and_stays_until_a_key_is_pressed() {
        let mut w = Widgets::new(&Theme::default());
        let t0 = Instant::now();
        let text = format!("{}and the way out is /clone", "the session is not saved ".repeat(7));
        assert!(text.len() > 190);
        w.notify(text, Level::Error, t0);
        for i in 0..4 {
            w.notify(format!("later news {i}"), Level::Info, t0 + ms(100));
        }
        let shown = |w: &Widgets| {
            let area = Rect::new(0, 0, 80, w.height_above(80));
            let mut buf = Buffer::empty(area);
            w.render_above(area, &mut buf, &Theme::default());
            let cells = buf.content().iter().map(ratatui::buffer::Cell::symbol);
            cells
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert!(shown(&w).contains("and the way out is /clone"), "{}", shown(&w));
        w.key_pressed(t0 + ms(500));
        w.tick(t0 + Duration::from_secs(3600));
        assert!(shown(&w).contains("/clone"), "nobody was there: it stays");
        assert_eq!(w.height_above(80), 3);
        w.key_pressed(t0 + Duration::from_secs(3601));
        assert_eq!(w.height_above(80), 0);
        w.notify("word ".repeat(500), Level::Error, t0);
        assert_eq!(usize::from(w.height_above(40)), MAX_ERROR_ROWS);
        assert!(shown(&w).ends_with("..."));
    }

    #[test]
    fn working_animates_until_cleared() {
        let mut w = Widgets::new(&Theme::default());
        let t0 = Instant::now();
        w.set_working(Some("Working...".into()), t0);
        assert_eq!(w.next_deadline(t0), Some(t0));
        assert!(w.tick(t0));
        assert!(w.next_deadline(t0).is_some_and(|d| d > t0));
        w.set_working(Some("Reading files".into()), t0 + ms(100));
        assert_eq!(w.height_above(80), 1);
        w.set_working(None, t0 + ms(200));
        w.set_working(None, t0 + ms(200));
        assert_eq!(w.next_deadline(t0 + ms(200)), None);
        assert_eq!(w.height_above(80), 0);
    }

    #[test]
    fn an_uncapped_widget_keeps_every_line() {
        let mut w = Widgets::new(&Theme::default());
        let lines = (0..12).map(|i| Line::from(format!("queued {i}"))).collect();
        w.set_uncapped_widget("queue", Some(lines), Placement::AboveEditor);
        assert_eq!(
            w.height_above(80),
            12,
            "no cut line, and the last queued message is shown"
        );
    }

    #[test]
    fn widgets_replace_move_and_cut() {
        let mut w = Widgets::new(&Theme::default());
        let lines = |n: usize| Some((0..n).map(|i| Line::from(format!("l{i}"))).collect());
        w.set_widget("a", lines(2), Placement::AboveEditor);
        w.set_widget("b", lines(12), Placement::AboveEditor);
        assert_eq!(w.height_above(80), 2 + 10 + 1);
        w.set_widget("a", lines(1), Placement::BelowEditor);
        assert_eq!((w.height_above(80), w.height_below(80)), (11, 1));
        w.set_widget("b", None, Placement::AboveEditor);
        assert_eq!(w.height_above(80), 0);
        w.set_header(lines(3));
        assert_eq!(w.header_height(), 3);
    }
}
