//! The Needs you section of the Todo tab: the session's open questions, one block each, above the todo list. A block is the
//! question's text and its options (or a note that it takes a typed answer). The first question takes the keys: `←` `→`
//! pick an option, `enter` sends it, `e` writes an answer, `d` dismisses the question and `esc` drops a typed answer.
//! These are the Board's answer keys, moved here with the questions. The host records the answer, then sends the next
//! snapshot, which drops the question, and the next question takes the keys.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Modifier;
use ratatui::text::Line;
use spidair_session::{InboxItem, Question};

use crate::panel::side::ViewRequest;
use crate::prompt_frame::icons::IconMode;
use crate::text;
use crate::theme::{Theme, Token};

/// The session's open questions, and the answer keys of the first one.
#[derive(Debug, Default)]
pub(super) struct Questions {
    /// The open questions, in the order the snapshot gives them.
    items: Vec<Question>,
    /// The option the first question's `←` `→` picked, by its index.
    pick: usize,
    /// The answer being written (`e`) to the first question.
    typing: Option<String>,
    /// What the keys asked the app to do: the host records the answer or the dismissal.
    request: Option<ViewRequest>,
}

/// An option's line: its marker (the pick's), its text, and the `(recommended)` and `(default)` the question names.
fn option_label(q: &Question, option: &str, picked: bool, ascii: bool) -> String {
    let marker = match (picked, ascii) {
        (true, true) => "(*)",
        (false, true) => "( )",
        (true, false) => "●",
        (false, false) => "○",
    };
    let mut label = format!("  {marker} {option}");
    if q.recommended.as_deref() == Some(option) {
        label.push_str(" (recommended)");
    }
    if q.default.as_deref() == Some(option) {
        label.push_str(" (default)");
    }
    label
}

impl Questions {
    /// Takes the session's inbox snapshot: its open questions, those neither answered nor dismissed, in its order. A
    /// new first question starts on its default option, with no answer written.
    pub(super) fn set(&mut self, items: &[InboxItem]) {
        let open: Vec<Question> = items
            .iter()
            .filter_map(|item| match item {
                InboxItem::Question(q) if !q.done && q.answer.is_none() => Some(q.clone()),
                _ => None,
            })
            .collect();
        let first_changed = open.first().map(|q| &q.id) != self.items.first().map(|q| &q.id);
        self.items = open;
        if first_changed {
            self.pick = self.default_pick();
            self.typing = None;
        }
    }

    /// The open questions, in order.
    pub(super) fn items(&self) -> &[Question] {
        &self.items
    }

    /// Whether a typed answer is being written: the keys go to it.
    pub(super) fn typing(&self) -> bool {
        self.typing.is_some()
    }

    /// The request the keys left for the app, taken once.
    pub(super) fn take_request(&mut self) -> Option<ViewRequest> {
        self.request.take()
    }

    /// Whether `key` is for the first question: it would pick, answer or dismiss.
    pub(super) fn takes(&self, key: KeyEvent) -> bool {
        let Some(first) = self.items.first() else {
            return false;
        };
        match key.code {
            KeyCode::Left | KeyCode::Right => !first.options.is_empty(),
            KeyCode::Enter => true,
            KeyCode::Char('e' | 'd') => key.modifiers.is_empty(),
            // A typed answer takes every key.
            _ => self.typing(),
        }
    }

    /// The rows from the top of [`Self::lines`] to the last one of the first question; 0 without questions.
    pub(super) fn first_rows(&self, theme: &Theme, width: usize, icons: IconMode) -> usize {
        // The head of the section stands above the block, and the blank line that ends the block does not count.
        self.items
            .first()
            .map_or(0, |q| self.block(q, true, theme, width.max(8), icons).len())
    }

    /// The keys of the first question. Returns whether the key was used; without questions no key is.
    pub(super) fn on_key(&mut self, key: KeyEvent) -> bool {
        if self.typing.is_some() {
            return self.typing_key(key);
        }
        let Some(first) = self.items.first() else {
            return false;
        };
        let n = first.options.len();
        match key.code {
            KeyCode::Left if n > 0 => self.pick = self.pick.saturating_sub(1),
            KeyCode::Right if n > 0 => self.pick = (self.pick + 1).min(n - 1),
            KeyCode::Enter => {
                if let Some(answer) = self.picked().map(str::to_owned) {
                    self.answer_first(answer);
                }
            }
            KeyCode::Char('e') if key.modifiers.is_empty() => self.typing = Some(String::new()),
            KeyCode::Char('d') if key.modifiers.is_empty() => {
                self.request = Some(ViewRequest::DoneInbox { id: first.id.clone() });
            }
            _ => return false,
        }
        true
    }

    /// The keys of a typed answer: the text, `enter` sends it (an empty one is dropped), `esc` drops it.
    fn typing_key(&mut self, key: KeyEvent) -> bool {
        let Some(text) = self.typing.as_mut() else {
            return false;
        };
        match key.code {
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => text.push(c),
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Enter => {
                let answer = text.trim().to_owned();
                if answer.is_empty() {
                    self.typing = None;
                } else {
                    self.answer_first(answer);
                }
            }
            KeyCode::Esc => self.typing = None,
            _ => {}
        }
        true
    }

    /// Pasted text goes into the answer being typed, on one line; false when none is.
    pub(super) fn on_paste(&mut self, pasted: &str) -> bool {
        let Some(answer) = self.typing.as_mut() else {
            return false;
        };
        answer.push_str(&text::one_line(pasted));
        true
    }

    /// The option the first question's pick names, when it has options.
    fn picked(&self) -> Option<&str> {
        self.items.first()?.options.get(self.pick).map(String::as_str)
    }

    /// The option the first question starts on: its default, else its first.
    fn default_pick(&self) -> usize {
        match self.items.first() {
            Some(q) => q
                .default
                .as_ref()
                .and_then(|d| q.options.iter().position(|o| o == d))
                .unwrap_or(0),
            None => 0,
        }
    }

    /// Sends `answer` to the first question: the host records it. The question leaves the list with the next snapshot.
    fn answer_first(&mut self, answer: String) {
        if let Some(q) = self.items.first() {
            self.request = Some(ViewRequest::AnswerQuestion {
                id: q.id.clone(),
                answer,
            });
        }
        self.typing = None;
    }

    /// The Needs you section, `width` columns wide: its heading, then a block per question. Empty without questions.
    pub(super) fn lines(&self, theme: &Theme, width: usize, icons: IconMode) -> Vec<Line<'static>> {
        if self.items.is_empty() {
            return Vec::new();
        }
        let width = width.max(8);
        let mut lines = vec![Line::styled(
            "Needs you",
            theme.fg(Token::Accent).add_modifier(Modifier::BOLD),
        )];
        for (i, q) in self.items.iter().enumerate() {
            lines.extend(self.block(q, i == 0, theme, width, icons));
        }
        lines
    }

    /// One question's block: its text, its options (the first question's pick marked), a note when it is free text, the
    /// first question's typed answer, and a blank line after.
    fn block(&self, q: &Question, first: bool, theme: &Theme, width: usize, icons: IconMode) -> Vec<Line<'static>> {
        let ascii = icons == IconMode::Ascii;
        let head = theme.fg(Token::Accent).add_modifier(Modifier::BOLD);
        let option_style = theme.fg(Token::Text);
        let mut lines = text::wrap(
            &Line::styled(q.text.clone(), theme.fg(Token::Text).add_modifier(Modifier::BOLD)),
            width,
        );
        lines.extend(q.options.iter().enumerate().map(|(k, option)| {
            let picked = first && k == self.pick;
            let style = if picked { head } else { option_style };
            text::truncate(&Line::styled(option_label(q, option, picked, ascii), style), width, "…")
        }));
        if q.options.is_empty() {
            let note = if first {
                "  free text: e writes the answer"
            } else {
                "  free text"
            };
            lines.push(Line::styled(note, theme.fg(Token::Dim)));
        }
        if let Some(typed) = self.typing.as_deref().filter(|_| first) {
            let answer = format!("  answer: {typed}_");
            lines.push(text::truncate(&Line::styled(answer, head), width, "…"));
        }
        lines.push(Line::raw(""));
        lines
    }
}
