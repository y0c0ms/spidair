//! The approval question of a tool call that needs the user's leave (approval modes ask, cached, write): the tool, what
//! the call does (the command, or the diff of an edit or write, see `spidair_approve`'s detail) and the choices. Keys:
//! `y` allow once, `a` allow for this session (only where the question offers it: modes cached and write), `n` deny;
//! arrows or Tab move, Enter picks, Esc denies.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use spidair_approve::AskRequest;

use super::{Chrome, DialogOutcome, option_row};
use crate::component::{Component, Handled};
use crate::theme::Theme;

/// The choices in the order the outcome's index names them: [`DialogOutcome::Selected`] with the index of the choice.
/// "Allow for this session" is listed only when the question offers it; deny is always last.
const HINTS_SESSION: &[(&str, &str)] = &[
    ("y", "once"),
    ("a", "session"),
    ("n", "deny"),
    ("enter", "select"),
    ("esc", "deny"),
];
const HINTS_ONCE: &[(&str, &str)] = &[("y", "once"), ("n", "deny"), ("enter", "select"), ("esc", "deny")];

/// The approval question as a dialog. `outcome` is `Selected(i)` for the choice `i` of the list [`ApprovalDialog::new`]
/// made, `Cancelled` for Esc.
#[derive(Debug, Clone)]
pub struct ApprovalDialog {
    chrome: Chrome,
    labels: Vec<&'static str>,
    /// Whether "allow for this session" is one of the labels.
    session: bool,
    selected: usize,
    outcome: Option<DialogOutcome>,
}

impl ApprovalDialog {
    /// The question for `request`: its tool as the title, its detail under it. "Allow once" is highlighted first, or Deny
    /// when `request.deny_focused`.
    pub fn new(request: &AskRequest) -> Self {
        let description = (!request.detail.is_empty()).then(|| request.detail.clone());
        let (labels, hints) = if request.offers_session {
            (vec!["Allow once", "Allow for this session", "Deny"], HINTS_SESSION)
        } else {
            (vec!["Allow once", "Deny"], HINTS_ONCE)
        };
        let selected = if request.deny_focused { labels.len() - 1 } else { 0 };
        Self {
            chrome: Chrome::new(format!("Allow {}?", request.tool), description, hints),
            labels,
            session: request.offers_session,
            selected,
            outcome: None,
        }
    }

    /// `Some` once a choice was made or the question dismissed.
    pub fn outcome(&self) -> Option<DialogOutcome> {
        self.outcome.clone()
    }
}

impl Component for ApprovalDialog {
    fn height(&mut self, width: u16) -> u16 {
        self.chrome
            .height(u16::try_from(self.labels.len()).unwrap_or(u16::MAX), width)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let body = self
            .labels
            .iter()
            .enumerate()
            .map(|(i, label)| option_row(label, i == self.selected, theme))
            .collect::<Vec<Line<'static>>>();
        self.chrome.render(area, buf, theme, Line::default(), body);
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        let count = self.labels.len();
        let choice = match key.code {
            KeyCode::Char('y' | 'Y') => 0,
            KeyCode::Char('a' | 'A') if self.session => 1,
            KeyCode::Char('n' | 'N') => count - 1,
            KeyCode::Enter => self.selected,
            KeyCode::Esc => {
                self.outcome = Some(DialogOutcome::Cancelled);
                return Handled::Consumed;
            }
            KeyCode::Up | KeyCode::BackTab => {
                self.selected = (self.selected + count - 1) % count;
                return Handled::Consumed;
            }
            KeyCode::Down | KeyCode::Tab => {
                self.selected = (self.selected + 1) % count;
                return Handled::Consumed;
            }
            _ => return Handled::Ignored,
        };
        self.outcome = Some(DialogOutcome::Selected(choice));
        Handled::Consumed
    }

    fn cursor(&self, _area: Rect) -> Option<Position> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEventKind, KeyEventState, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn request() -> AskRequest {
        AskRequest {
            tool: "bash".into(),
            pattern: "rm".into(),
            summary: "bash `rm x`".into(),
            detail: "rm x".into(),
            offers_session: true,
            deny_focused: false,
        }
    }

    #[test]
    fn letters_and_enter_pick_a_choice() {
        let cases = [
            (vec![KeyCode::Char('y')], DialogOutcome::Selected(0)),
            (vec![KeyCode::Char('A')], DialogOutcome::Selected(1)),
            (vec![KeyCode::Char('n')], DialogOutcome::Selected(2)),
            (vec![KeyCode::Enter], DialogOutcome::Selected(0)),
            (vec![KeyCode::Down, KeyCode::Enter], DialogOutcome::Selected(1)),
            (vec![KeyCode::Up, KeyCode::Enter], DialogOutcome::Selected(2)),
            (vec![KeyCode::Esc], DialogOutcome::Cancelled),
        ];
        for (keys, want) in cases {
            let mut d = ApprovalDialog::new(&request());
            assert_eq!(d.outcome(), None);
            for k in keys {
                d.handle_key(key(k));
            }
            assert_eq!(d.outcome(), Some(want));
        }
    }

    #[test]
    fn ask_mode_offers_only_once_and_deny() {
        let mut req = request();
        req.offers_session = false;
        let cases = [
            (vec![KeyCode::Char('y')], DialogOutcome::Selected(0)),
            (vec![KeyCode::Char('n')], DialogOutcome::Selected(1)),
            (vec![KeyCode::Down, KeyCode::Enter], DialogOutcome::Selected(1)),
            (vec![KeyCode::Up, KeyCode::Enter], DialogOutcome::Selected(1)),
        ];
        for (keys, want) in cases {
            let mut d = ApprovalDialog::new(&req);
            for k in keys {
                d.handle_key(key(k));
            }
            assert_eq!(d.outcome(), Some(want));
        }
        let mut d = ApprovalDialog::new(&req);
        assert_eq!(d.labels, ["Allow once", "Deny"]);
        assert_eq!(d.handle_key(key(KeyCode::Char('a'))), Handled::Ignored);
    }

    /// A question that starts on Deny: Enter picks Deny (the last choice), with or without the session choice.
    #[test]
    fn a_deny_focused_question_starts_on_deny() {
        let mut once_only = request();
        once_only.offers_session = false;
        once_only.deny_focused = true;
        let mut d = ApprovalDialog::new(&once_only);
        d.handle_key(key(KeyCode::Enter));
        assert_eq!(d.outcome(), Some(DialogOutcome::Selected(1)));
        let mut with_session = request();
        with_session.deny_focused = true;
        let mut d = ApprovalDialog::new(&with_session);
        d.handle_key(key(KeyCode::Enter));
        assert_eq!(d.outcome(), Some(DialogOutcome::Selected(2)));
    }

    #[test]
    fn other_keys_are_not_taken() {
        let mut d = ApprovalDialog::new(&request());
        assert_eq!(d.handle_key(key(KeyCode::Char('x'))), Handled::Ignored);
        assert_eq!(d.outcome(), None);
    }

    #[test]
    fn the_title_names_the_tool_and_the_detail_is_the_description() {
        let d = ApprovalDialog::new(&request());
        assert_eq!(d.chrome.title, "Allow bash?");
        assert_eq!(d.chrome.description.as_deref(), Some("rm x"));
    }

    /// The reasons of a dangerous command were cut at the edge of a narrow terminal.
    #[test]
    fn a_reason_is_read_to_its_end_at_a_narrow_width() {
        let mut req = request();
        req.detail = "git stash drop; rm -rf ~\nRule rm.recursive-force-root-or-home: rm -rf of the root or home directory is always blocked.".into();
        let mut d = ApprovalDialog::new(&req);
        let shown = |d: &mut ApprovalDialog, width: u16| {
            let area = Rect::new(0, 0, width, d.height(width));
            let mut buf = Buffer::empty(area);
            d.render(area, &mut buf, &Theme::default());
            let cells = buf.content().iter().map(ratatui::buffer::Cell::symbol);
            cells
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        let narrow = shown(&mut d, 44);
        assert!(
            narrow.contains("home directory is always blocked. Allow once")
                || narrow.contains("always blocked. → Allow once"),
            "{narrow}"
        );
        assert!(d.height(44) > d.height(130));
        // Up to 14 rows of reasons are wrapped; a longer text (a diff) keeps one row per line, so the choices stay on the screen.
        let line = |n: usize| format!("{} end{n}", "word ".repeat(9));
        let detail = |lines: usize| (1..=lines).map(line).collect::<Vec<_>>().join("\n");
        req.detail = detail(7);
        let read = shown(&mut ApprovalDialog::new(&req), 44);
        assert!(read.contains("end1 word") && read.contains("word end7"), "{read}");
        req.detail = detail(8);
        let mut cut = ApprovalDialog::new(&req);
        assert!(!shown(&mut cut, 44).contains("end1"));
        assert_eq!(cut.height(44), cut.height(130));
        req.detail = "x".repeat(60).lines().cycle().take(20).collect::<Vec<_>>().join("\n");
        let mut d = ApprovalDialog::new(&req);
        assert_eq!(d.height(44), d.height(130));
    }
}
