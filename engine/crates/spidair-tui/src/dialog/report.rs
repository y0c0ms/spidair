//! A read-only text report (`/usage`, `/changelog`): its lines, no filter, no highlighted row. A line wider than the
//! dialog wraps. Esc, Enter and `q` close it; Up, Down, Page Up and Page Down scroll it when the rows do not fit.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::{Chrome, DialogOutcome};
use crate::component::{Component, Handled};
use crate::theme::{Theme, Token};

/// Rows of the text window; a longer report scrolls.
const MAX_VISIBLE: usize = 10;
const HINTS: &[(&str, &str)] = &[("esc", "close")];
/// The hints of a report that does not fit: how to see the rest.
const SCROLL_HINTS: &[(&str, &str)] = &[("↑↓ pgup/pgdn", "scroll"), ("esc", "close")];

/// A report: `lines` under `title`, wrapped to the dialog's width. `outcome` is `Cancelled` once it is closed.
#[derive(Debug, Clone)]
pub struct Report {
    chrome: Chrome,
    lines: Vec<String>,
    /// `lines` wrapped for a dialog `width` columns wide: what is on screen.
    rows: Vec<String>,
    width: u16,
    /// Index of the first row shown.
    top: usize,
    outcome: Option<DialogOutcome>,
}

impl Report {
    /// A report titled `title` over `lines`, from the top.
    pub fn new(title: impl Into<String>, lines: Vec<String>) -> Self {
        Self {
            chrome: Chrome::new(title, None, HINTS),
            rows: lines.clone(),
            lines,
            width: 0,
            top: 0,
            outcome: None,
        }
    }

    /// `Some` once the report is closed.
    pub fn outcome(&self) -> Option<DialogOutcome> {
        self.outcome.clone()
    }

    /// Wraps the lines again when the width changed.
    fn lay_out(&mut self, width: u16) {
        if width == self.width {
            return;
        }
        self.width = width;
        self.rows = self.lines.iter().flat_map(|line| fitted(line, width)).collect();
        self.scroll_by(0);
        self.chrome.hints = if self.scrolls() { SCROLL_HINTS } else { HINTS };
    }

    /// Text rows shown: the rows, up to [`MAX_VISIBLE`] (at least one, so the dialog keeps its shape when empty).
    fn text_rows(&self) -> usize {
        self.rows.len().clamp(1, MAX_VISIBLE)
    }

    /// Whether it has more rows than it shows.
    pub(super) fn scrolls(&self) -> bool {
        self.rows.len() > MAX_VISIBLE
    }

    /// Moves the window by `delta` rows, kept within the report.
    fn scroll_by(&mut self, delta: isize) {
        let last = self.rows.len().saturating_sub(MAX_VISIBLE);
        self.top = self.top.saturating_add_signed(delta).min(last);
    }
}

/// `line` in the rows it takes in a dialog `width` columns wide. The rows after the first of a `- ` list item stand
/// under its text.
fn fitted(line: &str, width: u16) -> Vec<String> {
    // A line that fits stays as it is: the columns of `/usage` are spaces.
    if UnicodeWidthStr::width(line) <= usize::from(width.saturating_sub(2)) {
        return vec![line.to_owned()];
    }
    let (mark, text, indent, columns) = match line.strip_prefix("- ") {
        Some(text) => ("- ", text, "  ", width.saturating_sub(2)),
        None => ("", line, "", width),
    };
    super::wrapped(text, columns)
        .enumerate()
        .map(|(i, row)| format!("{}{row}", if i == 0 { mark } else { indent }))
        .collect()
}

impl Component for Report {
    fn height(&mut self, width: u16) -> u16 {
        self.lay_out(width);
        self.chrome
            .height(u16::try_from(self.text_rows()).unwrap_or(u16::MAX), width)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        self.lay_out(area.width);
        // The gap line tells where the window is, when there is more than fits.
        let gap = if self.scrolls() {
            let end = (self.top + MAX_VISIBLE).min(self.rows.len());
            Line::styled(
                format!("  ({}-{}/{})", self.top + 1, end, self.rows.len()),
                theme.fg(Token::Muted),
            )
        } else {
            Line::default()
        };
        let mut body: Vec<Line<'static>> = self
            .rows
            .iter()
            .skip(self.top)
            .take(MAX_VISIBLE)
            .map(|line| Line::from(Span::styled(line.clone(), theme.fg(Token::Text))))
            .collect();
        body.resize(self.text_rows(), Line::default());
        self.chrome.render(area, buf, theme, gap, body);
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        let page = isize::try_from(MAX_VISIBLE).unwrap_or(isize::MAX);
        match key.code {
            KeyCode::Esc | KeyCode::Enter => self.outcome = Some(DialogOutcome::Cancelled),
            KeyCode::Char('q') if key.modifiers == KeyModifiers::NONE => self.outcome = Some(DialogOutcome::Cancelled),
            KeyCode::Up => self.scroll_by(-1),
            KeyCode::Down => self.scroll_by(1),
            KeyCode::PageUp => self.scroll_by(-page),
            KeyCode::PageDown => self.scroll_by(page),
            // Control shortcuts (Ctrl+C) stay the app's; every other key is swallowed, so nothing reaches the editor.
            _ if key.modifiers.contains(KeyModifiers::CONTROL) => return Handled::Ignored,
            _ => {}
        }
        Handled::Consumed
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyModifiers;
    use ratatui::layout::Rect;

    use super::*;
    use crate::dialog::Dialog;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn numbered(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("line {i}")).collect()
    }

    /// The rows of `report` drawn in a `width` x `height` area.
    fn rendered(report: &mut Report, width: u16, height: u16) -> Vec<String> {
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        report.render(area, &mut buf, &Theme::default());
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn shows_its_lines_with_no_filter_or_highlight() {
        let mut report = Report::new("Provider Usage", vec!["▸ Anthropic".into(), "  connected".into()]);
        let height = report.height(40);
        let rows = rendered(&mut report, 40, height);
        assert!(rows.iter().any(|r| r.contains("Provider Usage")), "{rows:?}");
        assert!(rows.iter().any(|r| r.contains("▸ Anthropic")), "{rows:?}");
        assert!(rows.iter().any(|r| r.contains("  connected")), "{rows:?}");
        assert!(
            rows.iter().all(|r| !r.contains("filter") && !r.contains('→')),
            "{rows:?}"
        );
        assert!(
            rows.iter().any(|r| r.contains("esc") && r.contains("close")),
            "{rows:?}"
        );
    }

    /// The changelog's lines are paragraphs: nothing is cut off at the right edge, at a wide and a narrow size.
    #[test]
    fn a_long_line_wraps_and_is_read_to_its_end() {
        let long = format!("- {} the end", "word ".repeat(30));
        let mut report = Report::new("What's New", vec!["## day".into(), long, String::new(), "after".into()]);
        for width in [110, 40] {
            let height = report.height(width);
            let rows = rendered(&mut report, width, height);
            let shown = rows.iter().map(|r| r.trim()).collect::<Vec<_>>().join(" ");
            assert_eq!(shown.matches("word").count(), 30, "{width}: {rows:?}");
            assert!(
                shown.contains("the end") && shown.contains("after"),
                "{width}: {rows:?}"
            );
            // The rows of a list item after its first stand under its text.
            let first = rows.iter().position(|r| r.trim_start().starts_with("- word")).unwrap();
            assert!(rows[first + 1].starts_with("   word"), "{width}: {rows:?}");
        }
    }

    /// Only a report with more rows than it shows says how to scroll and takes Page Up and Down from the transcript
    /// behind it; Up and Down move it one row.
    #[test]
    fn only_a_report_that_does_not_fit_scrolls_and_says_so() {
        for (lines, scrolls) in [(3, false), (MAX_VISIBLE, false), (MAX_VISIBLE + 1, true)] {
            let mut report = Report::new("Provider Usage", numbered(lines));
            let height = report.height(40);
            let rows = rendered(&mut report, 40, height);
            assert_eq!(rows.iter().any(|r| r.contains("scroll")), scrolls, "{lines}: {rows:?}");
            assert_eq!(Dialog::Report(report).is_cut(), scrolls, "{lines}");
        }
        let mut report = Report::new("Provider Usage", numbered(MAX_VISIBLE + 5));
        report.height(40);
        report.handle_key(key(KeyCode::Down));
        report.handle_key(key(KeyCode::Down));
        let down = rendered(&mut report, 40, 16);
        assert!(down.iter().any(|r| r.contains("(3-12/15)")), "{down:?}");
        report.handle_key(key(KeyCode::Up));
        let up = rendered(&mut report, 40, 16);
        assert!(up.iter().any(|r| r.contains("(2-11/15)")), "{up:?}");
    }

    #[test]
    fn letters_change_nothing_and_esc_closes() {
        let mut report = Report::new("Provider Usage", numbered(3));
        let before = rendered(&mut report, 40, 12);
        for c in "line 2q".chars().filter(|c| *c != 'q') {
            assert_eq!(report.handle_key(key(KeyCode::Char(c))), Handled::Consumed);
        }
        assert_eq!(rendered(&mut report, 40, 12), before);
        assert_eq!(report.handle_key(key(KeyCode::Up)), Handled::Consumed);
        assert_eq!(report.outcome(), None);
        assert_eq!(report.handle_key(key(KeyCode::Esc)), Handled::Consumed);
        assert_eq!(report.outcome(), Some(DialogOutcome::Cancelled));
    }

    #[test]
    fn enter_and_q_close_too() {
        for code in [KeyCode::Enter, KeyCode::Char('q')] {
            let mut report = Report::new("Provider Usage", numbered(2));
            report.handle_key(key(code));
            assert_eq!(report.outcome(), Some(DialogOutcome::Cancelled), "{code:?}");
        }
    }

    #[test]
    fn a_long_report_scrolls_a_page_at_a_time_within_its_lines() {
        let mut report = Report::new("Provider Usage", numbered(MAX_VISIBLE + 5));
        assert_eq!(report.height(40), report.chrome.height(10, 40));
        let first = rendered(&mut report, 40, 16);
        assert!(first.iter().any(|r| r.contains("(1-10/15)")), "{first:?}");
        report.handle_key(key(KeyCode::PageDown));
        let second = rendered(&mut report, 40, 16);
        assert!(second.iter().any(|r| r.contains("(6-15/15)")), "{second:?}");
        assert!(second.iter().any(|r| r.contains("line 15")), "{second:?}");
        report.handle_key(key(KeyCode::PageDown));
        assert!(rendered(&mut report, 40, 16).iter().any(|r| r.contains("(6-15/15)")));
        report.handle_key(key(KeyCode::PageUp));
        report.handle_key(key(KeyCode::PageUp));
        assert!(rendered(&mut report, 40, 16).iter().any(|r| r.contains("(1-10/15)")));
        assert_eq!(report.outcome(), None);
    }
}
