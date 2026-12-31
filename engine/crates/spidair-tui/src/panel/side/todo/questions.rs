//! The Needs you section of the Todo tab: the session's waiting questions, one block each, above the todo list, newest
//! first. A block says who asked and how long ago, then the question's text and its options (or a note that it takes a
//! typed answer). The first question takes the keys: `←` `→` pick an option, `enter` sends it, `e` writes an answer,
//! `d` dismisses the question and `esc` drops a typed answer. `D` dismisses all of them, after a `y`. The host records
//! it, then sends the next snapshot, which drops the question, and the next one takes the keys. A question that closes
//! by itself while its answer is being written stands until the answer is sent or dropped.
//!
//! Under the todo list, a `seen` line counts the questions that closed without an answer given here; `s` or a click
//! lists them, each with why it closed.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Modifier;
use ratatui::text::Line;
use spidair_session::{InboxItem, Question};

use crate::panel::side::ViewRequest;
use crate::prompt_frame::icons::IconMode;
use crate::text;
use crate::theme::{Theme, Token};

/// How long `enter` and `d` wait after a newer question took the first place: a key already on its way was meant for the
/// question that stood there.
const DISPLACED_GUARD: Duration = Duration::from_millis(750);

/// What the section's lines are built for.
#[derive(Debug, Clone, Copy)]
pub(super) struct Draw<'a> {
    pub(super) theme: &'a Theme,
    /// The columns of a line.
    pub(super) width: usize,
    pub(super) icons: IconMode,
    /// The time the ages are counted from, unix ms.
    pub(super) now: u64,
}

impl Draw<'_> {
    /// At least the columns an option's mark needs.
    fn wide(self) -> Self {
        Self {
            width: self.width.max(8),
            ..self
        }
    }
}

/// The session's questions, and the answer keys of the first waiting one.
#[derive(Debug, Default)]
pub(super) struct Questions {
    /// The waiting questions, the newest first; one the operator is on stays first.
    items: Vec<Question>,
    /// The closed ones, the newest first.
    closed: Vec<Question>,
    /// The option the first question's `←` `→` picked, by its index.
    pick: usize,
    /// The answer being written (`e`) to the first question.
    typing: Option<String>,
    /// The questions `D` asked about, while it waits for its `y`; empty otherwise.
    confirming: Vec<String>,
    /// The closed ones are listed.
    show_closed: bool,
    /// When another question took the first place from one the operator had not done with.
    displaced: Option<Instant>,
    /// What the keys asked the app to do: the host records the answer or the dismissal.
    request: Option<ViewRequest>,
}

/// Who asked: the subagent run's agent, the command guard, or the session's own agent.
fn asker(q: &Question) -> &str {
    match &q.run {
        Some(run) => &run.agent,
        None if q.is_notice() => "command guard",
        None => "agent",
    }
}

/// How long before `now` `then` was (both unix ms), as a head line says it.
fn age(then: u64, now: u64) -> String {
    let secs = now.saturating_sub(then) / 1000;
    match secs {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86_400 => format!("{}h ago", secs / 3600),
        86_400..604_800 => format!("{}d ago", secs / 86_400),
        _ => format!("{}w ago", secs / 604_800),
    }
}

/// `questions` the newest first; of two asked at the same time, the one written later.
fn newest_first(mut questions: Vec<Question>) -> Vec<Question> {
    questions.reverse();
    questions.sort_by_key(|q| std::cmp::Reverse(q.asked_at));
    questions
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
    /// Takes the session's inbox snapshot: its waiting questions and its closed ones. A new first question starts on
    /// its default option, with no answer written. A question the operator is on (an option picked, an answer being
    /// written) keeps the first place while it waits.
    pub(super) fn set(&mut self, items: &[InboxItem]) {
        let questions = items.iter().filter_map(|item| match item {
            InboxItem::Question(q) => Some(q.clone()),
            _ => None,
        });
        let (waiting, others): (Vec<Question>, Vec<Question>) = questions.partition(Question::waits);
        let mut waiting = newest_first(waiting);
        let before = self.items.first().map(|q| q.id.clone());
        // The first one stopped waiting with nothing done here: it closed, or its run ended and took the default.
        let by_itself = others
            .iter()
            .find(|q| {
                before.as_ref() == Some(&q.id)
                    && (q.by_default
                        || q.closed
                            .as_deref()
                            .is_some_and(|why| why != spidair_session::CLOSED_DISMISSED))
            })
            .cloned();
        self.closed = newest_first(others.into_iter().filter(|q| q.closed.is_some()).collect());
        let on_it = self.typing.is_some() || self.pick != self.default_pick();
        let held = before.as_ref().and_then(|id| waiting.iter().position(|q| &q.id == id));
        if let Some(at) = held
            && on_it
        {
            let q = waiting.remove(at);
            waiting.insert(0, q);
        }
        let lost = held.is_some() || by_itself.is_some();
        if held.is_none()
            && let Some(q) = by_itself.filter(|_| self.typing.is_some())
        {
            // The rest of what he writes must not reach the next question as keys.
            waiting.insert(0, q);
        }
        let changed = waiting.first().map(|q| &q.id) != before.as_ref();
        self.items = waiting;
        if changed {
            self.pick = self.default_pick();
            self.typing = None;
            // A key on its way was meant for the one that stood there: it still waits, or it closed by itself.
            self.displaced = lost.then(Instant::now);
        }
        self.confirming.retain(|id| self.items.iter().any(|q| &q.id == id));
    }

    /// Whether there is nothing to show, waiting or closed.
    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty() && self.closed.is_empty()
    }

    /// Whether `D` waits for its yes.
    pub(super) fn confirming(&self) -> bool {
        !self.confirming.is_empty()
    }

    /// Drops an unanswered `D`.
    pub(super) fn keep_all(&mut self) {
        self.confirming.clear();
    }

    /// Lets the wait after a newer question's arrival end, as time would.
    #[cfg(test)]
    pub(super) fn rest(&mut self) {
        self.displaced = None;
    }

    /// Whether the closed questions are listed.
    pub(super) fn shows_closed(&self) -> bool {
        self.show_closed
    }

    /// Lists the closed questions, or stops listing them.
    pub(super) fn toggle_closed(&mut self) {
        self.show_closed = !self.show_closed;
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

    /// Whether `key` is for the first question or all of them: it would pick, answer or dismiss.
    pub(super) fn takes(&self, key: KeyEvent) -> bool {
        let Some(first) = self.items.first() else {
            return false;
        };
        match key.code {
            KeyCode::Left | KeyCode::Right => !first.options.is_empty(),
            KeyCode::Enter | KeyCode::Char('D') => true,
            KeyCode::Char('e' | 'd') => key.modifiers.is_empty(),
            // A typed answer and the yes of `D` take every key.
            _ => self.typing() || self.confirming(),
        }
    }

    /// The rows from the top of [`Self::lines`] to the last one of the first question; 0 without questions.
    pub(super) fn first_rows(&self, draw: Draw<'_>) -> usize {
        // The head of the section stands above the block, and the blank line that ends the block does not count.
        let confirm = self.confirm_lines(draw.wide()).len();
        self.items
            .first()
            .map_or(0, |q| confirm + self.block(q, true, draw.wide()).len())
    }

    /// The keys of the questions. Returns whether the key was used; without questions no key is.
    pub(super) fn on_key(&mut self, key: KeyEvent) -> bool {
        if self.confirming() {
            let ids = std::mem::take(&mut self.confirming);
            if key.code == KeyCode::Char('y') {
                self.request = Some(ViewRequest::DismissInbox { ids });
            }
            return true;
        }
        if self.typing.is_some() {
            return self.typing_key(key);
        }
        // `D` comes with shift or without, as the terminal says it.
        let plain = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        match key.code {
            KeyCode::Char('s') if key.modifiers.is_empty() && !self.closed.is_empty() => {
                self.toggle_closed();
                return true;
            }
            KeyCode::Char('D') if plain && !self.items.is_empty() => {
                self.confirming = self.items.iter().map(|q| q.id.clone()).collect();
                return true;
            }
            _ => {}
        }
        let Some(first) = self.items.first() else {
            return false;
        };
        let n = first.options.len();
        let guarded = self
            .displaced
            .is_some_and(|at| DISPLACED_GUARD.checked_sub(at.elapsed()).is_some());
        match key.code {
            KeyCode::Left if n > 0 => self.pick = self.pick.saturating_sub(1),
            KeyCode::Right if n > 0 => self.pick = (self.pick + 1).min(n - 1),
            KeyCode::Enter if guarded => {}
            KeyCode::Enter => {
                if let Some(answer) = self.picked().map(str::to_owned) {
                    self.answer_first(answer);
                }
            }
            KeyCode::Char('e') if key.modifiers.is_empty() => self.typing = Some(String::new()),
            KeyCode::Char('d') if key.modifiers.is_empty() && guarded => {}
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
                    self.items.retain(Question::waits);
                } else {
                    self.answer_first(answer);
                }
            }
            KeyCode::Esc => {
                self.typing = None;
                // One that closed while it was answered goes now.
                self.items.retain(Question::waits);
                self.pick = self.default_pick();
            }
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

    /// The Needs you section, `width` columns wide, at `now` (unix ms): its heading, then a block per waiting question.
    /// Empty without one.
    pub(super) fn lines(&self, draw: Draw<'_>) -> Vec<Line<'static>> {
        if self.items.is_empty() {
            return Vec::new();
        }
        let draw = draw.wide();
        let theme = draw.theme;
        let mut lines = vec![Line::styled(
            "Needs you",
            theme.fg(Token::Accent).add_modifier(Modifier::BOLD),
        )];
        lines.extend(self.confirm_lines(draw));
        for (i, q) in self.items.iter().enumerate() {
            lines.extend(self.block(q, i == 0, draw));
        }
        lines
    }

    /// What `D` asks, above the questions; empty while it asks nothing.
    fn confirm_lines(&self, draw: Draw<'_>) -> Vec<Line<'static>> {
        if !self.confirming() {
            return Vec::new();
        }
        let style = draw.theme.fg(Token::Error).add_modifier(Modifier::BOLD);
        let ask = format!("Dismiss all {}?", self.confirming.len());
        [ask.as_str(), "y yes · any other key keeps them"]
            .into_iter()
            .flat_map(|part| text::wrap(&Line::styled(part.to_owned(), style), draw.width))
            .collect()
    }

    /// The `seen` line and, while they are listed, the closed questions under it; empty without one. The `seen` line is
    /// the first.
    pub(super) fn seen_lines(&self, draw: Draw<'_>) -> Vec<Line<'static>> {
        if self.closed.is_empty() {
            return Vec::new();
        }
        let Draw {
            theme,
            width,
            icons,
            now,
        } = draw.wide();
        let ascii = icons == IconMode::Ascii;
        let (mark, word) = match (self.show_closed, ascii) {
            (false, false) => ("▸", "shows"),
            (true, false) => ("▾", "hides"),
            (false, true) => (">", "shows"),
            (true, true) => ("v", "hides"),
        };
        let count = self.closed.len();
        let mut head = format!("{mark} seen · {count} (s {word})");
        if text::width(&head) > width {
            head = format!("{mark} seen · {count} (s)");
        }
        let mut lines = vec![text::truncate(&Line::styled(head, theme.fg(Token::Muted)), width, "…")];
        if !self.show_closed {
            return lines;
        }
        for q in &self.closed {
            lines.extend(text::wrap(&Line::styled(q.text.clone(), theme.fg(Token::Muted)), width));
            let why = q.closed.as_deref().unwrap_or_default();
            let about = format!("  {why} · {} · {}", asker(q), age(q.asked_at, now));
            lines.extend(text::wrap(&Line::styled(about, theme.fg(Token::Dim)), width));
        }
        lines
    }

    /// One question's block: who asked and when, its text, its options (the first question's pick marked), a note when it
    /// is free text, the first question's typed answer, and a blank line after.
    fn block(&self, q: &Question, first: bool, draw: Draw<'_>) -> Vec<Line<'static>> {
        let Draw {
            theme,
            width,
            icons,
            now,
        } = draw;
        let ascii = icons == IconMode::Ascii;
        let head = theme.fg(Token::Accent).add_modifier(Modifier::BOLD);
        let option_style = theme.fg(Token::Text);
        let mut about = format!("{} · {}", asker(q), age(q.asked_at, now));
        // A narrow column drops the "ago", not the age.
        if text::width(&about) > width {
            about = about.replace(" ago", "");
        }
        let mut lines = vec![text::truncate(&Line::styled(about, theme.fg(Token::Dim)), width, "…")];
        lines.extend(text::wrap(
            &Line::styled(q.text.clone(), theme.fg(Token::Text).add_modifier(Modifier::BOLD)),
            width,
        ));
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
