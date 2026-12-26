//! The approval question of a tool call that needs the user's leave (approval modes ask, cached, write): the tool, what
//! the call does (the command, or the diff of an edit or write, see `spidair_approve`'s detail) and the choices. Keys:
//! `y` allow once, `a` allow for this session (only where the question offers it: modes cached and write), `n` deny;
//! arrows or Tab move, Enter picks, Esc denies.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use spidair_approve::AskRequest;

use super::{Chrome, DialogOutcome, is_chord, option_row};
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
    pub(super) chrome: Chrome,
    labels: Vec<String>,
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
        let once = "Allow once".to_owned();
        let (labels, hints) = if request.offers_session {
            (vec![once, session_label(request), "Deny".to_owned()], HINTS_SESSION)
        } else {
            (vec![once, "Deny".to_owned()], HINTS_ONCE)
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

/// What "for this session" will cover: for the shell, every command of one program or the one command asked about.
fn session_label(request: &AskRequest) -> String {
    let pattern = &request.pattern;
    if request.tool != "bash" {
        "Allow for this session".to_owned()
    } else if pattern.contains(char::is_whitespace) {
        "Allow this exact command for this session".to_owned()
    } else {
        format!("Allow every `{pattern}` command for this session")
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
        // Ctrl+A and Ctrl+Y are the prompt's editing keys: typed with a chord, a letter is no answer.
        if is_chord(key) {
            return Handled::Ignored;
        }
        if self.chrome.page(key.code) {
            return Handled::Consumed;
        }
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

    /// A shell grant is for a program or for one command: the choice says which before it is taken.
    #[test]
    fn the_session_choice_says_what_it_covers() {
        let label = |tool: &str, pattern: &str| {
            let mut req = request();
            (req.tool, req.pattern) = (tool.into(), pattern.into());
            ApprovalDialog::new(&req).labels[1].clone()
        };
        assert_eq!(label("bash", "cargo"), "Allow every `cargo` command for this session");
        assert_eq!(label("bash", "sudo ls"), "Allow this exact command for this session");
        assert_eq!(label("edit", "src"), "Allow for this session");
        assert_eq!(label("subagent", "a model"), "Allow for this session");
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

    /// The description rows of a dialog 20 rows high, read page by page. Every page must show the choices.
    fn read_by_paging(d: &mut ApprovalDialog, width: u16) -> String {
        let area = Rect::new(0, 0, width, 20);
        let mut read: Vec<String> = Vec::new();
        loop {
            let mut buf = Buffer::empty(area);
            d.render(area, &mut buf, &Theme::default());
            let rows: Vec<String> = buf
                .content()
                .chunks(usize::from(width))
                .map(|row| row.iter().map(ratatui::buffer::Cell::symbol).collect())
                .collect();
            let shown = |text: &str| rows.iter().position(|row| row.contains(text));
            assert!(shown("Allow once").and(shown("Deny")).is_some(), "{width}: {rows:#?}");
            // "lines 1-9 of 40 · PgUp/PgDn", under the rows it counts.
            let at = shown("PgUp/PgDn").expect("a page position");
            let numbers: Vec<usize> = rows[at]
                .split(|c: char| !c.is_ascii_digit())
                .filter_map(|n| n.parse().ok())
                .collect();
            let (first, last, total) = (numbers[0], numbers[1], numbers[2]);
            assert!(first <= read.len() + 1, "{width}: a page skips rows: {rows:#?}");
            read.extend_from_slice(&rows[at + read.len() - last..at]);
            if last == total {
                return read.concat();
            }
            d.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        }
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
        // A long command is wrapped too: the pages show all of it, and every page keeps the choices on screen.
        let mut lines: Vec<String> = (1..=30).map(|n| format!("{} end{n}", "word ".repeat(9))).collect();
        lines.push("x".repeat(100));
        req.detail = lines.join("\n");
        for width in [44, 130] {
            let read = read_by_paging(&mut ApprovalDialog::new(&req), width);
            let letters = |text: &str| text.split_whitespace().collect::<String>();
            assert_eq!(letters(&read), letters(&req.detail), "{width}");
        }
    }
}
