//! A read-only text report (`/usage`, `/changelog`): its lines, no filter, no highlighted row. Esc, Enter and `q` close it;
//! Page Up and Page Down scroll it when the lines do not fit.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::{Chrome, DialogOutcome};
use crate::component::{Component, Handled};
use crate::theme::{Theme, Token};

/// Rows of the text window; a longer report scrolls.
const MAX_VISIBLE: usize = 10;
const HINTS: &[(&str, &str)] = &[("esc", "close")];

/// A report: `lines` under `title`, shown as they are. `outcome` is `Cancelled` once it is closed.
#[derive(Debug, Clone)]
pub struct Report {
    chrome: Chrome,
    lines: Vec<String>,
    /// Index of the first line shown.
    top: usize,
    outcome: Option<DialogOutcome>,
}

impl Report {
    /// A report titled `title` over `lines`, from the top.
    pub fn new(title: impl Into<String>, lines: Vec<String>) -> Self {
        Self {
            chrome: Chrome::new(title, None, HINTS),
            lines,
            top: 0,
            outcome: None,
        }
    }

    /// `Some` once the report is closed.
    pub fn outcome(&self) -> Option<DialogOutcome> {
        self.outcome.clone()
    }

    /// Text rows shown: the lines, up to [`MAX_VISIBLE`] (at least one, so the dialog keeps its shape when empty).
    fn text_rows(&self) -> usize {
        self.lines.len().clamp(1, MAX_VISIBLE)
    }

    fn scrolls(&self) -> bool {
        self.lines.len() > MAX_VISIBLE
    }

    /// Moves the window by `delta` lines, kept within the report.
    fn scroll_by(&mut self, delta: isize) {
        let last = self.lines.len().saturating_sub(MAX_VISIBLE);
        self.top = self.top.saturating_add_signed(delta).min(last);
    }
}

impl Component for Report {
    fn height(&mut self, width: u16) -> u16 {
        self.chrome
            .height(u16::try_from(self.text_rows()).unwrap_or(u16::MAX), width)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        // The gap line tells where the window is, when there is more than fits.
        let gap = if self.scrolls() {
            let end = (self.top + MAX_VISIBLE).min(self.lines.len());
            Line::styled(
                format!("  ({}-{}/{})", self.top + 1, end, self.lines.len()),
                theme.fg(Token::Muted),
            )
        } else {
            Line::default()
        };
        let mut body: Vec<Line<'static>> = self
            .lines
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
