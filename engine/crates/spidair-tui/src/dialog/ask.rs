//! The `ask_user_question` questionnaire in the TUI, after rpiv-ask-user-question's dialog. One tab per question; each
//! question lists its options, then the "Type something." row (a typed answer) and, for multi-select, a "Next" row
//! that commits the question. Several questions add a Submit tab. Esc abandons the whole questionnaire.
//!
//! Keys: ↑/↓ move (wrapping); Enter selects (multi-select: toggles, "Next" commits); Space toggles (multi-select);
//! 1-9 pick a numbered row; Tab/Shift+Tab or ←/→ switch questions (several questions). On the "Type something." row
//! every printable key types. Mouse: a left click moves to a row, and a click on the focused row selects it as Enter
//! does; the wheel moves the focus.

mod draft;
mod pointer;
mod preview;
mod submit;
mod view;

use std::collections::BTreeSet;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use spidair_ask::{Answer, AnswerKind, Answers, Question, Questionnaire};

use super::{DialogOutcome, paint};
use crate::component::{Component, Handled};
use crate::theme::Theme;
use draft::Draft;

/// One row of a question's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    /// Option `i` of the question.
    Option(usize),
    /// The "Type something." row.
    Other,
    /// Multi-select's "Next" row: commits the question.
    Next,
}

/// What a clickable line of the last render stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    Row(Row),
    /// Submit tab: 0 for "Submit answers", 1 for "Cancel".
    Choice(usize),
}

/// The state of one question.
#[derive(Debug, Clone, Default)]
struct Tab {
    /// Index into the question's rows.
    focus: usize,
    /// Multi-select: the checked options, by index.
    checked: BTreeSet<usize>,
    /// The "Type something." text.
    draft: Draft,
    /// The answer, once given.
    answer: Option<Answer>,
}

/// The questionnaire as a dialog. [`outcome`](Component) is `Answered` once submitted (or every question is answered
/// in a single-question questionnaire), `Cancelled` on Esc; [`into_answers`](Self::into_answers) gives the answers.
#[derive(Debug, Clone)]
pub struct AskDialog {
    questions: Vec<Question>,
    tabs: Vec<Tab>,
    /// The tab in front: a question, or the Submit tab (index `questions.len()`, several questions only).
    current: usize,
    /// Submit tab: 0 submits, 1 cancels.
    choice: usize,
    outcome: Option<DialogOutcome>,
    /// Where the last render drew: its area, the clickable lines (screen rows) and the cursor (screen cell).
    area: Rect,
    hits: Vec<(u16, Hit)>,
    cursor: Option<Position>,
}

impl AskDialog {
    /// A questionnaire on its first question, nothing answered.
    pub fn new(questionnaire: &Questionnaire) -> Self {
        let questions = questionnaire.questions().to_vec();
        Self {
            tabs: vec![Tab::default(); questions.len()],
            questions,
            current: 0,
            choice: 0,
            outcome: None,
            area: Rect::default(),
            hits: Vec::new(),
            cursor: None,
        }
    }

    /// `Some` once submitted (`Answered`), or abandoned with Esc (`Cancelled`).
    pub fn outcome(&self) -> Option<DialogOutcome> {
        self.outcome.clone()
    }

    /// The answers of a submitted questionnaire (questions without an answer are left out); `None` when abandoned.
    pub fn into_answers(self) -> Option<Answers> {
        (self.outcome == Some(DialogOutcome::Answered)).then(|| self.answers())
    }

    fn answers(&self) -> Answers {
        self.tabs.iter().filter_map(|t| t.answer.clone()).collect()
    }

    fn multi_question(&self) -> bool {
        self.questions.len() > 1
    }

    fn on_submit(&self) -> bool {
        self.multi_question() && self.current == self.questions.len()
    }

    fn is_multi_select(&self) -> bool {
        self.questions.get(self.current).is_some_and(|q| q.multi_select)
    }

    fn rows(&self) -> Vec<Row> {
        self.questions.get(self.current).map(view::rows_of).unwrap_or_default()
    }

    /// The focused row; `None` on the Submit tab.
    fn focus_row(&self) -> Option<Row> {
        if self.on_submit() {
            return None;
        }
        self.rows().get(self.tabs[self.current].focus).copied()
    }

    fn on_other(&self) -> bool {
        self.focus_row() == Some(Row::Other)
    }

    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.current]
    }

    fn move_focus(&mut self, forward: bool, wrap: bool) {
        let len = self.rows().len();
        if len == 0 {
            return;
        }
        let focus = self.tabs[self.current].focus;
        self.tab_mut().focus = step(focus, len, forward, wrap);
    }

    fn focus_on(&mut self, row: Row) {
        if let Some(i) = self.rows().iter().position(|r| *r == row) {
            self.tab_mut().focus = i;
        }
    }

    /// Moves to the next or previous tab, wrapping through the Submit tab.
    fn switch_by(&mut self, forward: bool) {
        let tabs = self.questions.len() + 1;
        self.switch_to(step(self.current, tabs, forward, true));
    }

    /// Shows tab `tab`; a question opens on its answer, or on its first row.
    fn switch_to(&mut self, tab: usize) {
        self.current = tab;
        self.choice = 0;
        if let Some(question) = self.questions.get(tab) {
            let focus = view::answered_focus(question, self.tabs[tab].answer.as_ref());
            self.tabs[tab].focus = focus;
        }
    }

    /// Records the answer of the current question and moves on: to the next question, the Submit tab, or (one
    /// question) out of the dialog.
    fn advance(&mut self) {
        if self.multi_question() {
            let next = (self.current + 1).min(self.questions.len());
            self.switch_to(next);
        } else {
            self.outcome = Some(DialogOutcome::Answered);
        }
    }

    fn record(&mut self, kind: AnswerKind, text: Option<String>, selected: Vec<String>, preview: Option<String>) {
        let Some(question) = self.questions.get(self.current) else {
            return;
        };
        let answer = Answer {
            question_index: self.current,
            question: question.question.clone(),
            kind,
            answer: text,
            selected,
            notes: None,
            preview,
        };
        self.tab_mut().answer = Some(answer);
    }

    /// The typed text of the current question, `None` when blank.
    fn draft_text(&self) -> Option<String> {
        let draft = &self.tabs[self.current].draft;
        (!draft.is_blank()).then(|| draft.text().to_owned())
    }

    /// The labels of the checked options, in the order the question lists them.
    fn checked_labels(&self) -> Vec<String> {
        let Some(question) = self.questions.get(self.current) else {
            return Vec::new();
        };
        let checked = &self.tabs[self.current].checked;
        question
            .options
            .iter()
            .enumerate()
            .filter(|(i, _)| checked.contains(i))
            .map(|(_, o)| o.label.clone())
            .collect()
    }

    /// Answers option `index` of a single-select question.
    fn answer_option(&mut self, index: usize) {
        let Some(option) = self.questions.get(self.current).and_then(|q| q.options.get(index)) else {
            return;
        };
        let (label, preview) = (option.label.clone(), option.preview.clone().filter(|p| !p.is_empty()));
        self.record(AnswerKind::Option, Some(label), Vec::new(), preview);
        self.advance();
    }

    /// Answers with the typed text (single-select "Type something.").
    fn answer_custom(&mut self) {
        let text = self.draft_text();
        self.record(AnswerKind::Custom, text, Vec::new(), None);
        self.advance();
    }

    /// Checks or unchecks option `index` of a multi-select question. The answer follows the checks: a question with
    /// nothing checked and no typed text is unanswered again.
    fn toggle(&mut self, index: usize) {
        let tab = self.tab_mut();
        if !tab.checked.remove(&index) {
            tab.checked.insert(index);
        }
        self.sync_multi();
    }

    /// The answer of a multi-select question follows what is checked and typed now.
    fn sync_multi(&mut self) {
        if !self.is_multi_select() {
            return;
        }
        let selected = self.checked_labels();
        let text = self.draft_text();
        if selected.is_empty() && text.is_none() {
            self.tab_mut().answer = None;
        } else {
            self.record(AnswerKind::Multi, text, selected, None);
        }
    }

    /// Commits a multi-select question with what is checked and typed (the "Next" row, or Enter on the typed row).
    fn commit_multi(&mut self) {
        let selected = self.checked_labels();
        let text = self.draft_text();
        self.record(AnswerKind::Multi, text, selected, None);
        self.advance();
    }

    /// What Enter does on `row`.
    fn activate(&mut self, row: Row) {
        match row {
            Row::Option(i) if self.is_multi_select() => self.toggle(i),
            Row::Option(i) => self.answer_option(i),
            Row::Next => self.commit_multi(),
            Row::Other if self.is_multi_select() => self.commit_multi(),
            Row::Other if self.draft_text().is_some() => self.answer_custom(),
            Row::Other => {}
        }
    }

    /// What a number key does: the typed row takes focus, an option is picked (multi-select: toggled).
    fn pick(&mut self, row: Row) {
        match row {
            Row::Other => self.focus_on(row),
            Row::Option(i) if self.is_multi_select() => self.toggle(i),
            Row::Option(i) => self.answer_option(i),
            Row::Next => {}
        }
    }

    fn choose(&mut self, index: usize) {
        self.outcome = Some(if index == 0 {
            DialogOutcome::Answered
        } else {
            DialogOutcome::Cancelled
        });
    }

    fn key(&mut self, key: KeyEvent) -> Handled {
        if key.code == KeyCode::Esc {
            self.outcome = Some(DialogOutcome::Cancelled);
            return Handled::Consumed;
        }
        if self.on_submit() {
            return self.submit_key(key.code);
        }
        if self.on_other() {
            return self.typing_key(key);
        }
        self.list_key(key)
    }

    /// Keys on a question's list.
    fn list_key(&mut self, key: KeyEvent) -> Handled {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Up => self.move_focus(false, true),
            KeyCode::Down => self.move_focus(true, true),
            KeyCode::Tab | KeyCode::Right if self.multi_question() => self.switch_by(true),
            KeyCode::BackTab | KeyCode::Left if self.multi_question() => self.switch_by(false),
            KeyCode::Enter => {
                if let Some(row) = self.focus_row() {
                    self.activate(row);
                }
            }
            KeyCode::Char(' ') => match self.focus_row() {
                Some(Row::Option(i)) if self.is_multi_select() => self.toggle(i),
                _ => return Handled::Ignored,
            },
            KeyCode::Char(c @ '1'..='9') if !ctrl => {
                let numbered = self.rows().into_iter().filter(|r| *r != Row::Next).nth(digit(c));
                let Some(row) = numbered else {
                    return Handled::Ignored;
                };
                self.pick(row);
            }
            _ => return Handled::Ignored,
        }
        Handled::Consumed
    }

    /// Keys on the "Type something." row: the text is edited; Enter answers, arrows still move.
    fn typing_key(&mut self, key: KeyEvent) -> Handled {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Enter => self.activate(Row::Other),
            KeyCode::Up => self.move_focus(false, true),
            KeyCode::Down => self.move_focus(true, true),
            KeyCode::Char('u') if ctrl => self.tab_mut().draft.clear(),
            KeyCode::Char(c) if !ctrl && !alt => self.tab_mut().draft.insert(c),
            KeyCode::Backspace => self.tab_mut().draft.backspace(),
            KeyCode::Delete => self.tab_mut().draft.delete(),
            KeyCode::Left => self.tab_mut().draft.left(),
            KeyCode::Right => self.tab_mut().draft.right(),
            KeyCode::Home => self.tab_mut().draft.home(),
            KeyCode::End => self.tab_mut().draft.end(),
            _ => return Handled::Ignored,
        }
        // A key that changes the text changes the answer: leaving the row by an arrow records nothing otherwise.
        if matches!(key.code, KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete) {
            self.sync_multi();
        }
        Handled::Consumed
    }

    /// Keys on the Submit tab.
    fn submit_key(&mut self, code: KeyCode) -> Handled {
        match code {
            KeyCode::Up | KeyCode::Down => self.choice ^= 1,
            KeyCode::Tab | KeyCode::Right => self.switch_by(true),
            KeyCode::BackTab | KeyCode::Left => self.switch_by(false),
            KeyCode::Enter => self.choose(self.choice),
            _ => return Handled::Ignored,
        }
        Handled::Consumed
    }
}

/// The index `steps` away from `index` in a list of `len` (`len` > 0): wrapping, or stopping at the ends.
fn step(index: usize, len: usize, forward: bool, wrap: bool) -> usize {
    match (forward, wrap) {
        (true, true) => (index + 1) % len,
        (false, true) => (index + len - 1) % len,
        (true, false) => (index + 1).min(len - 1),
        (false, false) => index.saturating_sub(1),
    }
}

/// The zero-based index of a digit key `'1'`..=`'9'`.
fn digit(c: char) -> usize {
    c.to_digit(10)
        .and_then(|d| usize::try_from(d).ok())
        .map_or(0, |d| d.saturating_sub(1))
}

impl Component for AskDialog {
    fn height(&mut self, width: u16) -> u16 {
        let rows = self.build(view::inner(width), &Theme::default()).lines.len();
        u16::try_from(rows).unwrap_or(u16::MAX)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let built = self.build(view::inner(area.width), theme).fitted(area.height);
        paint(area, buf, &built.lines, &[]);
        self.area = area;
        self.hits = built.hits.into_iter().map(|(y, hit)| (area.y + y, hit)).collect();
        // One column of padding, as `paint` gives every body line.
        self.cursor = built.cursor.map(|(x, y)| Position::new(area.x + 1 + x, area.y + y));
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        self.key(key)
    }

    fn handle_paste(&mut self, text: &str) -> Handled {
        if !self.on_other() {
            return Handled::Ignored;
        }
        self.tab_mut().draft.paste(text);
        self.sync_multi();
        Handled::Consumed
    }

    fn handle_mouse(&mut self, event: MouseEvent) -> Handled {
        self.mouse(event)
    }

    fn cursor(&self, _area: Rect) -> Option<Position> {
        self.cursor
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{MouseButton, MouseEventKind};
    use spidair_ask::{OptionItem, Questionnaire};

    use super::*;

    fn opt(label: &str, preview: Option<&str>) -> OptionItem {
        OptionItem {
            label: label.into(),
            description: format!("about {label}"),
            preview: preview.map(str::to_owned),
        }
    }

    fn question(text: &str, multi: bool, options: Vec<OptionItem>) -> Question {
        Question {
            question: text.into(),
            header: text.chars().take(8).collect(),
            options,
            multi_select: multi,
        }
    }

    /// The questionnaire the tool would validate from these questions.
    fn questionnaire(questions: &[Question]) -> Questionnaire {
        Questionnaire::from_args(serde_json::json!({ "questions": questions })).unwrap()
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ch(c: char) -> KeyEvent {
        key(KeyCode::Char(c))
    }

    fn press(dialog: &mut AskDialog, keys: &[KeyEvent]) {
        for k in keys {
            dialog.key(*k);
        }
    }

    fn single() -> AskDialog {
        AskDialog::new(&questionnaire(&[question(
            "Which library?",
            false,
            vec![opt("serde", Some("let x = 1;")), opt("nanoserde", None)],
        )]))
    }

    #[test]
    fn step_wraps_or_clamps() {
        assert_eq!(step(2, 3, true, true), 0);
        assert_eq!(step(0, 3, false, true), 2);
        assert_eq!(step(2, 3, true, false), 2);
        assert_eq!(step(0, 3, false, false), 0);
        assert_eq!(digit('3'), 2);
    }

    #[test]
    fn single_select_answers_on_enter_and_reports_the_preview() {
        let mut d = single();
        assert_eq!(d.outcome(), None);
        press(&mut d, &[key(KeyCode::Down), key(KeyCode::Enter)]);
        assert_eq!(d.outcome(), Some(DialogOutcome::Answered));
        let answers = d.into_answers().unwrap();
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0].kind, AnswerKind::Option);
        assert_eq!(answers[0].answer.as_deref(), Some("nanoserde"));
        assert_eq!(answers[0].preview, None, "only the focused option's preview is kept");

        let mut d = single();
        press(&mut d, &[key(KeyCode::Up)]);
        assert_eq!(
            d.focus_row(),
            Some(Row::Other),
            "Up wraps to the typed row, the last one"
        );
        press(&mut d, &[key(KeyCode::Up), key(KeyCode::Enter)]);
        let answers = d.into_answers().unwrap();
        assert_eq!(answers[0].answer.as_deref(), Some("nanoserde"));
        let mut d = single();
        press(&mut d, &[key(KeyCode::Enter)]);
        assert_eq!(d.into_answers().unwrap()[0].preview.as_deref(), Some("let x = 1;"));
    }

    #[test]
    fn number_keys_pick_rows_and_the_typed_row_takes_focus() {
        let mut d = single();
        press(&mut d, &[ch('2')]);
        assert_eq!(d.outcome(), Some(DialogOutcome::Answered));
        assert_eq!(d.into_answers().unwrap()[0].answer.as_deref(), Some("nanoserde"));

        let mut d = single();
        press(&mut d, &[ch('3'), ch('h'), ch('i')]);
        assert_eq!(d.outcome(), None, "the typed row takes focus; letters type");
        press(&mut d, &[key(KeyCode::Enter)]);
        let answers = d.into_answers().unwrap();
        assert_eq!(answers[0].kind, AnswerKind::Custom);
        assert_eq!(answers[0].answer.as_deref(), Some("hi"));

        let mut d = single();
        assert_eq!(d.key(ch('9')), Handled::Ignored, "no ninth row");
        assert_eq!(d.key(ch('x')), Handled::Ignored);
    }

    #[test]
    fn typed_row_ignores_blank_and_edits_the_text() {
        let mut d = single();
        press(&mut d, &[ch('3'), key(KeyCode::Enter), ch(' '), key(KeyCode::Enter)]);
        assert_eq!(d.outcome(), None, "a blank draft is no answer");
        press(&mut d, &[ch('a'), ch('b'), key(KeyCode::Left), key(KeyCode::Backspace)]);
        press(
            &mut d,
            &[ch('c'), key(KeyCode::Home), key(KeyCode::Delete), key(KeyCode::End)],
        );
        press(&mut d, &[KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)]);
        assert!(d.tabs[0].draft.is_blank());
        press(&mut d, &[ch('z')]);
        press(&mut d, &[key(KeyCode::Up), key(KeyCode::Down), key(KeyCode::Tab)]);
        assert_eq!(
            d.tabs[0].draft.text(),
            "z",
            "arrows move, Tab is not a key on the typed row"
        );
        press(&mut d, &[key(KeyCode::Enter)]);
        assert_eq!(d.into_answers().unwrap()[0].answer.as_deref(), Some("z"));
    }

    #[test]
    fn esc_abandons_to_none() {
        let mut d = single();
        press(&mut d, &[key(KeyCode::Down), key(KeyCode::Esc)]);
        assert_eq!(d.outcome(), Some(DialogOutcome::Cancelled));
        assert_eq!(d.into_answers(), None);
        let mut typing = single();
        press(&mut typing, &[ch('3'), key(KeyCode::Esc)]);
        assert_eq!(typing.into_answers(), None, "Esc also leaves the typed row");
    }

    #[test]
    fn multi_select_toggles_then_next_commits() {
        let mut d = AskDialog::new(&questionnaire(&[question(
            "Which features?",
            true,
            vec![opt("a", None), opt("b", None), opt("c", None)],
        )]));
        press(
            &mut d,
            &[
                ch(' '),
                key(KeyCode::Down),
                key(KeyCode::Enter),
                key(KeyCode::Down),
                key(KeyCode::Down),
            ],
        );
        assert_eq!(d.tabs[0].checked.len(), 2, "Space and Enter both toggle an option");
        assert_eq!(
            d.tabs[0].answer.as_ref().unwrap().selected,
            ["a", "b"],
            "the answer follows the checks"
        );
        press(&mut d, &[key(KeyCode::Down)]);
        assert_eq!(d.focus_row(), Some(Row::Next), "Next is last");
        press(&mut d, &[key(KeyCode::Enter)]);
        assert_eq!(d.outcome(), Some(DialogOutcome::Answered));
        let answers = d.into_answers().unwrap();
        assert_eq!(answers[0].kind, AnswerKind::Multi);
        assert_eq!(answers[0].selected, ["a", "b"]);
        assert_eq!(answers[0].answer, None);
    }

    #[test]
    fn multi_select_unchecking_everything_unanswers_and_typed_text_counts() {
        let mut d = AskDialog::new(&questionnaire(&[question(
            "Which?",
            true,
            vec![opt("a", None), opt("b", None)],
        )]));
        press(&mut d, &[ch('1'), ch('1')]);
        assert!(d.tabs[0].answer.is_none(), "unchecked again: no answer");
        press(&mut d, &[ch('3'), ch('x'), ch(' '), key(KeyCode::Enter)]);
        let answers = d.into_answers().unwrap();
        assert_eq!(
            answers[0].answer.as_deref(),
            Some("x "),
            "typed text joins the multi answer"
        );
        assert_eq!(answers[0].selected, Vec::<String>::new());
    }

    #[test]
    fn space_is_ignored_on_single_select_and_the_next_row() {
        let mut d = single();
        assert_eq!(d.key(ch(' ')), Handled::Ignored);
        let mut m = AskDialog::new(&questionnaire(&[question(
            "Q?",
            true,
            vec![opt("a", None), opt("b", None)],
        )]));
        press(&mut m, &[key(KeyCode::Up)]);
        assert_eq!(m.key(ch(' ')), Handled::Ignored, "Up wrapped to the Next row");
    }

    fn two_questions() -> AskDialog {
        AskDialog::new(&questionnaire(&[
            question("Auth method?", false, vec![opt("token", None), opt("cookie", None)]),
            question("Storage?", true, vec![opt("disk", None), opt("memory", None)]),
        ]))
    }

    #[test]
    fn multi_question_flow_gives_all_answers_through_submit() {
        let mut d = two_questions();
        press(&mut d, &[ch('2')]);
        assert_eq!(d.current, 1, "an answer moves to the next question");
        press(
            &mut d,
            &[ch(' '), key(KeyCode::Down), key(KeyCode::Down), key(KeyCode::Down)],
        );
        press(&mut d, &[key(KeyCode::Enter)]);
        assert_eq!(d.current, 2, "Next moves on to the Submit tab");
        assert_eq!(d.outcome(), None);
        assert!(d.on_submit());
        press(&mut d, &[key(KeyCode::Enter)]);
        assert_eq!(d.outcome(), Some(DialogOutcome::Answered));
        let answers = d.into_answers().unwrap();
        assert_eq!(answers.len(), 2);
        assert_eq!(answers[0].answer.as_deref(), Some("cookie"));
        assert_eq!(answers[1].selected, ["disk"]);
    }

    #[test]
    fn submit_tab_tabs_and_cancels_and_partial_submit_keeps_answers() {
        let mut d = two_questions();
        press(&mut d, &[ch('1'), key(KeyCode::BackTab)]);
        assert_eq!(d.current, 0, "Shift+Tab goes back");
        press(&mut d, &[key(KeyCode::Tab), key(KeyCode::Tab)]);
        assert!(d.on_submit(), "Tab moves through the questions to the Submit tab");
        press(&mut d, &[key(KeyCode::Right)]);
        assert_eq!(d.current, 0, "Right wraps to the first question");
        press(
            &mut d,
            &[
                key(KeyCode::Tab),
                key(KeyCode::Tab),
                key(KeyCode::Down),
                key(KeyCode::Enter),
            ],
        );
        assert_eq!(d.outcome(), Some(DialogOutcome::Cancelled), "Cancel abandons");
        assert_eq!(d.into_answers(), None);

        let mut d = two_questions();
        press(&mut d, &[ch('1'), key(KeyCode::Right), key(KeyCode::Enter)]);
        let answers = d.into_answers().unwrap();
        assert_eq!(answers.len(), 1, "a partial submit keeps the answers given");
        assert_eq!(answers[0].question_index, 0);
    }

    #[test]
    fn switching_into_a_multi_select_answer_focuses_next() {
        let mut d = two_questions();
        press(&mut d, &[ch('1'), ch(' '), key(KeyCode::Down), key(KeyCode::Enter)]);
        assert_eq!(
            d.current, 1,
            "Enter on a multi-select option toggles, it does not commit"
        );
        press(&mut d, &[key(KeyCode::Right), key(KeyCode::Left)]);
        assert_eq!(d.focus_row(), Some(Row::Next), "a multi-select answer reopens on Next");
    }

    #[test]
    fn paste_goes_to_the_typed_row_only() {
        let mut d = single();
        assert_eq!(d.handle_paste("x"), Handled::Ignored);
        press(&mut d, &[ch('3')]);
        assert_eq!(d.handle_paste("a\tb\nc"), Handled::Consumed);
        assert_eq!(d.tabs[0].draft.text(), "a b c");
    }

    fn area() -> Rect {
        Rect::new(0, 0, 60, 30)
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn mouse_click_focuses_then_selects() {
        let mut d = single();
        let mut buf = Buffer::empty(area());
        d.render(area(), &mut buf, &Theme::default());
        let row = d.hits.iter().find(|(_, h)| *h == Hit::Row(Row::Option(1))).unwrap().0;
        let down = MouseEventKind::Down(MouseButton::Left);
        assert_eq!(d.handle_mouse(mouse(down, 5, row)), Handled::Consumed);
        assert_eq!(d.outcome(), None, "the first click only moves to the row");
        assert_eq!(d.focus_row(), Some(Row::Option(1)));
        assert_eq!(d.handle_mouse(mouse(down, 5, row)), Handled::Consumed);
        assert_eq!(
            d.outcome(),
            Some(DialogOutcome::Answered),
            "a click on the focused row selects it"
        );
        assert_eq!(d.handle_mouse(mouse(down, 5, 0)), Handled::Ignored);
    }

    #[test]
    fn mouse_outside_the_area_and_wheel() {
        let mut d = single();
        let mut buf = Buffer::empty(area());
        d.render(area(), &mut buf, &Theme::default());
        let down = MouseEventKind::Down(MouseButton::Left);
        assert_eq!(d.handle_mouse(mouse(down, 5, 40)), Handled::Ignored);
        assert_eq!(
            d.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Right), 5, 5)),
            Handled::Ignored
        );
        assert_eq!(
            d.handle_mouse(mouse(MouseEventKind::ScrollDown, 5, 5)),
            Handled::Consumed
        );
        assert_eq!(d.focus_row(), Some(Row::Option(1)));
        assert_eq!(
            d.handle_mouse(mouse(MouseEventKind::ScrollDown, 5, 5)),
            Handled::Consumed
        );
        assert_eq!(d.focus_row(), Some(Row::Other), "the wheel moves to the typed row");
        d.handle_mouse(mouse(MouseEventKind::ScrollDown, 5, 5));
        assert_eq!(d.focus_row(), Some(Row::Other), "and stops at the last row");
        assert_eq!(d.handle_mouse(mouse(MouseEventKind::Moved, 5, 5)), Handled::Ignored);
    }

    #[test]
    fn mouse_on_submit_choices() {
        let mut d = two_questions();
        press(&mut d, &[ch('1'), ch(' ')]);
        d.current = 2;
        d.choice = 0;
        let mut buf = Buffer::empty(area());
        d.render(area(), &mut buf, &Theme::default());
        let cancel = d.hits.iter().find(|(_, h)| *h == Hit::Choice(1)).unwrap().0;
        let down = MouseEventKind::Down(MouseButton::Left);
        d.handle_mouse(mouse(down, 5, cancel));
        assert_eq!(d.choice, 1);
        d.handle_mouse(mouse(down, 5, cancel));
        assert_eq!(d.outcome(), Some(DialogOutcome::Cancelled));
    }

    /// The dialog as drawn in `width` by `height`, one line per row.
    fn drawn(d: &mut AskDialog, width: u16, height: u16) -> String {
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        d.render(area, &mut buf, &Theme::default());
        let row = |y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>();
        (0..height).map(row).collect::<Vec<_>>().join("\n")
    }

    /// Whatever has the keys is on screen, with the key hints, in a window shorter than the dialog.
    #[test]
    fn a_dialog_taller_than_the_screen_shows_what_has_the_keys() {
        let long = |name: &str| OptionItem {
            label: name.into(),
            description: "a description that goes on ".repeat(4),
            preview: Some("p\n".repeat(12)),
        };
        let mut d = AskDialog::new(&questionnaire(&[question(
            &"Which one should it be, of all of them? ".repeat(4),
            false,
            vec![long("first"), long("second"), long("third"), long("fourth")],
        )]));
        assert!(d.height(60) > 16);
        let shown = drawn(&mut d, 60, 16);
        assert!(shown.contains("first") && shown.contains("Enter to select"), "{shown}");
        for (name, downs) in [("second", 1), ("fourth", 2)] {
            for _ in 0..downs {
                d.key(key(KeyCode::Down));
            }
            let shown = drawn(&mut d, 60, 16);
            assert!(shown.contains(&format!("{name} ")), "{name}:\n{shown}");
            assert!(shown.contains("Enter to select") && shown.starts_with('─'), "{shown}");
            // A click lands on the row drawn under it.
            let y = shown.lines().position(|line| line.contains(name)).unwrap();
            let y = u16::try_from(y).unwrap();
            assert!(d.hits.iter().any(|(row, _)| *row == y), "{name} at {y}: {:?}", d.hits);
        }
        // The typed row and its cursor.
        d.key(key(KeyCode::Down));
        d.key(ch('z'));
        let shown = drawn(&mut d, 60, 16);
        let cursor = d.cursor(Rect::new(0, 0, 60, 16)).expect("a cursor");
        assert!(
            shown.lines().nth(usize::from(cursor.y)).unwrap().contains('z'),
            "{cursor:?}\n{shown}"
        );
    }

    /// The Submit tab wraps a long answer instead of cutting it at the edge.
    #[test]
    fn a_long_answer_is_whole_on_the_submit_tab() {
        let mut d = two_questions();
        press(&mut d, &[key(KeyCode::Right), ch('3')]);
        d.handle_paste(&format!("{} END", "word ".repeat(30)));
        press(&mut d, &[key(KeyCode::Enter)]);
        assert!(d.on_submit());
        let shown = drawn(&mut d, 60, 30);
        assert!(shown.contains("END"), "{shown}");
    }

    /// With the preview beside the list (a wide screen) the focused row is followed too.
    #[test]
    fn a_tall_dialog_with_a_preview_beside_the_list_follows_the_focus() {
        let option = |name: &str| opt(name, Some("p"));
        let mut d = AskDialog::new(&questionnaire(&[question(
            &"Which one? ".repeat(60),
            false,
            vec![option("first"), option("second"), option("third"), option("fourth")],
        )]));
        press(&mut d, &[key(KeyCode::Down), key(KeyCode::Down), key(KeyCode::Down)]);
        let shown = drawn(&mut d, 120, 12);
        assert!(shown.contains("fourth"), "{shown}");
    }

    /// Typed text is part of the answer however the row is left, and goes from it when it is cleared.
    #[test]
    fn the_typed_text_of_a_multi_select_question_follows_the_answer() {
        let mut d = two_questions();
        let answer = |d: &AskDialog| {
            d.tabs[1]
                .answer
                .as_ref()
                .map(|a| (a.answer.clone(), a.selected.clone()))
        };
        press(
            &mut d,
            &[
                key(KeyCode::Right),
                ch('1'),
                ch('3'),
                ch('s'),
                ch('3'),
                key(KeyCode::Up),
            ],
        );
        assert_eq!(answer(&d), Some((Some("s3".into()), vec!["disk".into()])));
        press(&mut d, &[key(KeyCode::Down), key(KeyCode::Backspace)]);
        assert_eq!(answer(&d), Some((Some("s".into()), vec!["disk".into()])));
        press(&mut d, &[key(KeyCode::Home), key(KeyCode::Delete)]);
        assert_eq!(
            answer(&d),
            Some((None, vec!["disk".into()])),
            "nothing typed, one checked"
        );
        d.handle_paste("tape");
        assert_eq!(answer(&d), Some((Some("tape".into()), vec!["disk".into()])));
        press(&mut d, &[KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)]);
        assert_eq!(answer(&d), Some((None, vec!["disk".into()])));
        // Unchecking the last one unanswers it.
        press(&mut d, &[key(KeyCode::Up), key(KeyCode::Up), ch(' ')]);
        assert_eq!(answer(&d), None);
        // Typed text in a single-select question is no answer until Enter.
        press(&mut d, &[key(KeyCode::Left), ch('3'), ch('x')]);
        assert!(d.tabs[0].answer.is_none());
    }
}
