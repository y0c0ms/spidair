//! Pick one item from a list (Pi `ui.select`), with type-to-filter. Text that is none of the choices takes none of them away:
//! they stay listed, and a whole line of it (typed and entered, or pasted) is handed to the app, which puts it into the prompt.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::{Chrome, DialogOutcome, option_row};
use crate::component::{Component, Handled};
use crate::editor::clean_paste;
use crate::theme::{Theme, Token};

/// Rows of the list window (Pi's `maxVisible`).
const MAX_VISIBLE: usize = 10;
/// Labels are padded to the longest one, up to this many columns, so descriptions line up.
const LABEL_COLUMN_MAX: usize = 32;
/// How much of a text that matches nothing is shown at least beside the long note about it.
const FILTER_MIN: usize = 24;
const HINTS: &[(&str, &str)] = &[
    ("↑↓", "navigate"),
    ("type", "filter"),
    ("enter", "select"),
    ("esc", "cancel"),
];

/// The most choices a list offers without naming the filter: they are read at a glance. Typing filters them all the same.
const FEW: usize = 6;
/// The hints of a list of at most [`FEW`] choices.
const HINTS_FEW: &[(&str, &str)] = &[("↑↓", "navigate"), ("enter", "select"), ("esc", "cancel")];

/// The hints of a list that is only read (`/hotkeys`).
const HINTS_READ: &[(&str, &str)] = &[("↑↓", "scroll"), ("type", "filter"), ("esc", "close")];

/// One entry of a [`Select`]. A text with a tab is the label and, after the tab, its description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectItem {
    /// What is shown and filtered on.
    pub label: String,
    /// Shown dimmed after the label.
    pub description: Option<String>,
}

impl<S: Into<String>> From<S> for SelectItem {
    fn from(label: S) -> Self {
        let label = label.into();
        match label.split_once('\t') {
            Some((label, description)) => Self {
                label: label.to_owned(),
                description: Some(description.to_owned()),
            },
            None => Self {
                label,
                description: None,
            },
        }
    }
}

/// What the typed text means for the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Typed {
    /// It filters the choices: Enter picks the highlighted one.
    Filters,
    /// It matches no choice: all of them are listed and none is highlighted, so an Enter picks nothing by accident.
    MatchesNone,
    /// It was a line for the prompt and is there now: as above, until a key chooses again.
    WentToPrompt,
    /// It was a program's message, which the agent gets: as above.
    WentToAgent,
}

/// The gap line's text for a filter that matches nothing, long and for a narrow screen.
const NO_MATCH: [&str; 2] = [
    "  matches no choice · ↑↓ choose · enter puts it in your prompt",
    "  no match · ↑↓ choose",
];
/// The gap line's text once a program's line went to the agent.
const TO_AGENT: [&str; 2] = [
    "A program's message came in here. The agent gets it after your answer. ↑↓ to choose.",
    "A program's message waits. ↑↓ choose",
];
/// The gap line's text once a line went to the prompt.
const TO_PROMPT: [&str; 2] = [
    "That text was not a choice, so it was kept for your prompt. ↑↓ to choose here.",
    "Text kept for the prompt. ↑↓ choose",
];

/// A list with a highlighted item. Typing filters (substring first, then letters in order), arrows, Page Up/Down,
/// Home/End move, Enter picks, Esc cancels.
#[derive(Debug, Clone)]
pub struct Select {
    chrome: Chrome,
    items: Vec<SelectItem>,
    filter: String,
    /// Indices into `items` that match the filter, best first.
    matches: Vec<usize>,
    /// Position in `matches`.
    selected: usize,
    typed: Typed,
    /// A line that is none of the choices, until the app takes it (see [`Select::take_line`]).
    line: Option<String>,
    outcome: Option<DialogOutcome>,
}

impl Select {
    /// A dialog titled `title` over `items`; the first item is highlighted. The first line of `title` is the heading, and
    /// what follows it explains it in the text colour.
    pub fn new<I: Into<SelectItem>>(title: impl Into<String>, items: impl IntoIterator<Item = I>) -> Self {
        let items: Vec<SelectItem> = items.into_iter().map(Into::into).collect();
        let title: String = title.into();
        let (title, description) = match title.split_once('\n') {
            Some((title, more)) => (title.to_owned(), Some(more.trim_start_matches('\n').to_owned())),
            None => (title, None),
        };
        let hints = if items.len() > FEW { HINTS } else { HINTS_FEW };
        Self {
            chrome: Chrome::new(title, description, hints),
            matches: (0..items.len()).collect(),
            items,
            filter: String::new(),
            selected: 0,
            typed: Typed::Filters,
            line: None,
            outcome: None,
        }
    }

    /// Adds a description below the title.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.chrome.description = Some(description.into());
        self
    }

    /// The list is only read: its key hints offer no choice.
    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.chrome.hints = HINTS_READ;
        self
    }

    /// Starts on item `index` (the value in use), when there is one.
    #[must_use]
    pub fn starting_at(mut self, index: usize) -> Self {
        self.selected = index.min(self.items.len().saturating_sub(1));
        self
    }

    /// The frame around the list.
    pub(super) fn chrome(&self) -> &Chrome {
        &self.chrome
    }

    /// The text typed so far.
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Index (into the original items) of the highlighted item; `None` when the typed text matches none.
    pub fn selected(&self) -> Option<usize> {
        (self.typed == Typed::Filters)
            .then(|| self.matches.get(self.selected).copied())
            .flatten()
    }

    /// The line typed and entered, or pasted, that is none of the choices: the prompt's text. Taken once.
    pub fn take_line(&mut self) -> Option<String> {
        self.line.take()
    }

    /// The line just taken was a program's message, not text for the prompt: the list says so.
    pub fn line_went_to_agent(&mut self) {
        self.typed = Typed::WentToAgent;
    }

    /// `Some` once an item was picked or the dialog cancelled.
    pub fn outcome(&self) -> Option<DialogOutcome> {
        self.outcome.clone()
    }

    /// The items that `filter` matches, best first.
    fn matching(&self, filter: &str) -> Vec<usize> {
        let mut scored: Vec<_> = (0..self.items.len())
            .filter_map(|i| score(&self.items[i].label, filter).map(|s| (s, i)))
            .collect();
        scored.sort_by_key(|&(s, _)| s);
        scored.into_iter().map(|(_, i)| i).collect()
    }

    fn set_filter(&mut self, filter: String) {
        self.matches = self.matching(&filter);
        self.filter = filter;
        self.selected = 0;
        self.typed = Typed::Filters;
        if self.matches.is_empty() {
            self.matches = (0..self.items.len()).collect();
            self.typed = Typed::MatchesNone;
        }
    }

    /// Hands `line` to the app and lists every choice again.
    fn give_line(&mut self, line: String) {
        self.set_filter(String::new());
        self.typed = Typed::WentToPrompt;
        self.line = Some(line);
    }

    /// Moves the highlight with `to` (from the position and the last one). With none highlighted, the key brings it back on
    /// the first choice, and the text that matched nothing goes.
    fn go(&mut self, to: impl FnOnce(usize, usize) -> usize) {
        if self.typed != Typed::Filters {
            self.set_filter(String::new());
            return;
        }
        let last = self.matches.len().saturating_sub(1);
        self.selected = to(self.selected, last).min(last);
    }

    fn move_by(&mut self, delta: isize) {
        self.go(|at, _| at.saturating_add_signed(delta));
    }

    fn enter(&mut self) {
        match self.typed {
            Typed::Filters => {
                if let Some(i) = self.selected() {
                    self.outcome = Some(DialogOutcome::Selected(i));
                }
            }
            Typed::MatchesNone => {
                let line = std::mem::take(&mut self.filter);
                self.give_line(line);
            }
            // The Enter that ends the pasted line, not an answer.
            Typed::WentToPrompt | Typed::WentToAgent => {}
        }
    }

    /// The line between the title and the list: the filter, or where the text went that is none of the choices.
    fn gap(&self, width: u16, theme: &Theme) -> Line<'static> {
        // The padding of the dialog's lines.
        let room = usize::from(width).saturating_sub(2);
        let note = |texts: [&'static str; 2], least: usize| {
            let [long, short] = texts;
            if long.width() + least <= room { long } else { short }
        };
        let label = "filter ";
        let muted = theme.fg(Token::Muted);
        let filter = |text: String| vec![Span::styled(label, muted), Span::styled(text, theme.fg(Token::Accent))];
        match self.typed {
            Typed::Filters if self.filter.is_empty() => Line::default(),
            Typed::Filters => Line::from(filter(self.filter.clone())),
            Typed::MatchesNone => {
                let note = note(NO_MATCH, label.width() + self.filter.width().min(FILTER_MIN));
                let left = room.saturating_sub(label.width() + note.width());
                let mut line = filter(crate::text::truncate(&Line::raw(self.filter.clone()), left, "…").to_string());
                line.push(Span::styled(note, theme.fg(Token::Warning)));
                Line::from(line)
            }
            Typed::WentToPrompt => Line::styled(note(TO_PROMPT, 0), theme.fg(Token::Warning)),
            Typed::WentToAgent => Line::styled(note(TO_AGENT, 0), theme.fg(Token::Warning)),
        }
    }

    /// Body rows reserved (list and scroll info): stable while filtering so the dialog does not jump.
    fn list_rows(&self) -> usize {
        self.items.len().clamp(1, MAX_VISIBLE) + usize::from(self.items.len() > MAX_VISIBLE)
    }

    fn label_column(&self) -> usize {
        let widest = self.items.iter().map(|i| i.label.width()).max().unwrap_or(0);
        widest.min(LABEL_COLUMN_MAX)
    }

    fn body(&self, theme: &Theme) -> Vec<Line<'static>> {
        if self.items.is_empty() {
            return vec![Line::styled("  No matches", theme.fg(Token::Muted))];
        }
        let len = self.matches.len();
        let start = self
            .selected
            .saturating_sub(MAX_VISIBLE / 2)
            .min(len.saturating_sub(MAX_VISIBLE));
        let end = (start + MAX_VISIBLE).min(len);
        let column = self.label_column();
        let mut rows: Vec<_> = (start..end)
            .map(|pos| {
                let item = &self.items[self.matches[pos]];
                let mut row = option_row(&item.label, Some(self.matches[pos]) == self.selected(), theme);
                if let Some(d) = &item.description {
                    let pad = column.saturating_sub(item.label.width()) + 2;
                    row.push_span(Span::styled(format!("{}{d}", " ".repeat(pad)), theme.fg(Token::Muted)));
                }
                row
            })
            .collect();
        if start > 0 || end < len {
            let info = format!("  ({}/{len})", self.selected + 1);
            rows.push(Line::styled(info, theme.fg(Token::Muted)));
        }
        rows
    }
}

/// How well `label` matches `query` (lower is better): a substring by its position, else the letters of `query`
/// in order by the span they cover. Case-insensitive. `None`: no match.
fn score(label: &str, query: &str) -> Option<(u8, usize)> {
    let label = label.to_lowercase();
    let query = query.to_lowercase();
    if let Some(pos) = label.find(&query) {
        return Some((0, pos));
    }
    let mut chars = label.char_indices();
    let mut first = None;
    let mut last = 0;
    for q in query.chars() {
        let (i, _) = chars.find(|&(_, c)| c == q)?;
        first.get_or_insert(i);
        last = i;
    }
    Some((1, last - first.unwrap_or(0)))
}

impl Component for Select {
    fn height(&mut self, width: u16) -> u16 {
        self.chrome
            .height(u16::try_from(self.list_rows()).unwrap_or(u16::MAX), width)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let gap = self.gap(area.width, theme);
        // A choice longer than the screen says that it goes on.
        let room = usize::from(area.width.saturating_sub(2));
        let mut body: Vec<_> = self
            .body(theme)
            .iter()
            .map(|line| crate::text::truncate(line, room, "…"))
            .collect();
        body.resize(self.list_rows(), Line::default());
        self.chrome.render(area, buf, theme, gap, body);
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        // A description that does not fit has the paging keys; a list that long has none to read.
        if self.chrome.page(key.code) {
            return Handled::Consumed;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let page = isize::try_from(MAX_VISIBLE).unwrap_or(isize::MAX);
        match key.code {
            KeyCode::Up => self.move_by(-1),
            KeyCode::Char('p') if ctrl => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::Char('n') if ctrl => self.move_by(1),
            KeyCode::PageUp => self.move_by(-page),
            KeyCode::PageDown => self.move_by(page),
            KeyCode::Home => self.go(|_, _| 0),
            KeyCode::End => self.go(|_, last| last),
            KeyCode::Enter => self.enter(),
            KeyCode::Esc => self.outcome = Some(DialogOutcome::Cancelled),
            KeyCode::Backspace => {
                let mut filter = self.filter.clone();
                filter.pop();
                self.set_filter(filter);
            }
            KeyCode::Char('u') if ctrl => self.set_filter(String::new()),
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.set_filter(format!("{}{c}", self.filter));
            }
            _ => return Handled::Ignored,
        }
        Handled::Consumed
    }

    fn handle_paste(&mut self, text: &str) -> Handled {
        // The line may become the prompt's text, so it is cleaned as a paste into the prompt is.
        let text = clean_paste(text);
        let text = text.trim();
        if text.is_empty() {
            return Handled::Consumed;
        }
        let filter = format!("{}{text}", self.filter);
        if text.contains('\n') || self.matching(&filter).is_empty() {
            self.give_line(text.to_owned());
        } else {
            self.set_filter(filter);
        }
        Handled::Consumed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn typed(s: &mut Select, text: &str) {
        for c in text.chars() {
            s.handle_key(key(KeyCode::Char(c)));
        }
    }

    #[test]
    fn score_prefers_substrings_then_tight_subsequences() {
        assert_eq!(score("Claude Sonnet", "son"), Some((0, 7)));
        assert_eq!(score("gpt-5", "G5"), Some((1, 4)));
        assert_eq!(score("abc", "cb"), None);
        assert_eq!(score("anything", ""), Some((0, 0)));
    }

    #[test]
    fn filtering_orders_and_selects_first_match() {
        let mut s = Select::new("Model", ["gpt-5", "sonnet", "opus", "gemini-pro", "son-of-gpt"]);
        typed(&mut s, "son");
        assert_eq!(s.filter(), "son");
        assert_eq!(s.matches, [1, 4]);
        assert_eq!(s.selected(), Some(1));
        typed(&mut s, "x");
        assert_eq!(s.selected(), None);
        s.handle_key(key(KeyCode::Backspace));
        s.handle_key(key(KeyCode::Down));
        s.handle_key(key(KeyCode::Enter));
        assert_eq!(s.outcome(), Some(DialogOutcome::Selected(4)));
        // the substring in "gpt-5" beats the scattered letters in "gemini-pro"
        let mut s = Select::new("Model", ["gemini-pro", "gpt-5"]);
        typed(&mut s, "gp");
        assert_eq!(s.matches, [1, 0]);
        s.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(s.matches, [0, 1]);
        s.handle_paste("pro\n");
        assert_eq!(s.filter(), "pro");
    }

    const CHOICES: [&str; 3] = ["Send as is", "Compact first, then send", "Cancel"];

    #[test]
    fn a_line_that_matches_nothing_goes_to_the_prompt_and_the_choices_stay() {
        let mut s = Select::new("The cache expired", CHOICES);
        typed(&mut s, "[wake] check: hello");
        assert_eq!(s.matches, [0, 1, 2], "every choice is still listed");
        assert_eq!(s.selected(), None, "and none is highlighted");
        assert_eq!(s.take_line(), None, "not before the line is entered");
        s.handle_key(key(KeyCode::Enter));
        assert_eq!(s.outcome(), None, "the line's Enter answers nothing");
        assert_eq!(s.take_line().as_deref(), Some("[wake] check: hello"));
        assert_eq!(s.filter(), "", "the next text starts afresh");
        s.handle_key(key(KeyCode::Enter));
        assert_eq!(s.outcome(), None, "nothing is highlighted to pick");
        s.handle_key(key(KeyCode::Down));
        assert_eq!(s.selected(), Some(0), "an arrow brings the highlight back");
        s.handle_key(key(KeyCode::Down));
        s.handle_key(key(KeyCode::Enter));
        assert_eq!(s.outcome(), Some(DialogOutcome::Selected(1)));
    }

    #[test]
    fn a_pasted_line_that_is_no_choice_is_the_prompts_and_its_enter_answers_nothing() {
        let mut s = Select::new("The cache expired", CHOICES);
        s.handle_paste("first line\nsecond line\n");
        assert_eq!(s.take_line().as_deref(), Some("first line\nsecond line"));
        s.handle_key(key(KeyCode::Enter));
        assert_eq!(s.outcome(), None, "the Enter typed after the paste is not an answer");
        s.handle_paste("");
        assert_eq!(s.take_line(), None);
        s.handle_paste("compact");
        assert_eq!(
            (s.take_line(), s.selected()),
            (None, Some(1)),
            "a choice's name still filters"
        );
    }

    #[test]
    fn a_pasted_line_is_cleaned_as_a_paste_into_the_prompt_is() {
        let mut s = Select::new("The cache expired", CHOICES);
        s.handle_paste("line1\nline2\r\n\u{7}\u{1b}[31mred\u{1b}[0m\0nul\u{7f}");
        assert_eq!(s.take_line().as_deref(), Some("line1\nline2\n[31mred[0mnul"));
        s.handle_paste("com\u{7}pact");
        assert_eq!((s.filter(), s.selected()), ("compact", Some(1)), "a filter too");
        s.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        s.handle_paste("\u{7}\0");
        assert_eq!((s.take_line(), s.filter()), (None, ""), "nothing is left of it");
    }

    #[test]
    fn the_note_of_an_unmatched_text_is_whole_at_every_width() {
        let theme = Theme::default();
        for (width, note) in [(120, NO_MATCH[0]), (40, NO_MATCH[1])] {
            let mut s = Select::new("The cache expired", CHOICES);
            typed(&mut s, &"[wake] a long line ".repeat(9));
            let line = s.gap(width, &theme);
            assert!(line.width() <= usize::from(width) - 2, "{width}: {line:?}");
            assert!(line.to_string().ends_with(note), "{width}: {line:?}");
            assert!(line.to_string().starts_with("filter [wake] "), "{width}: {line:?}");
            s.handle_key(key(KeyCode::Enter));
            assert_eq!(s.gap(width, &theme).to_string(), TO_PROMPT[usize::from(width == 40)]);
            s.line_went_to_agent();
            assert_eq!(s.gap(width, &theme).to_string(), TO_AGENT[usize::from(width == 40)]);
            assert!(s.gap(width, &theme).width() <= usize::from(width) - 2, "{width}");
        }
    }

    #[test]
    fn navigation_clamps() {
        let items: Vec<String> = (1..=40).map(|i| format!("item {i}")).collect();
        let mut s = Select::new("Pick", items);
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        s.handle_key(key(KeyCode::Up));
        assert_eq!(s.selected(), Some(0));
        s.handle_key(key(KeyCode::PageDown));
        assert_eq!(s.selected(), Some(10));
        s.handle_key(ctrl('n'));
        s.handle_key(ctrl('p'));
        s.handle_key(key(KeyCode::Down));
        assert_eq!(s.selected(), Some(11));
        s.handle_key(key(KeyCode::End));
        assert_eq!(s.selected(), Some(39));
        s.handle_key(key(KeyCode::PageDown));
        assert_eq!(s.selected(), Some(39));
        s.handle_key(key(KeyCode::PageUp));
        assert_eq!(s.selected(), Some(29));
        s.handle_key(key(KeyCode::Home));
        assert_eq!(s.selected(), Some(0));
        assert_eq!(s.handle_key(key(KeyCode::F(2))), Handled::Ignored);
        s.handle_key(key(KeyCode::Esc));
        assert_eq!(s.outcome(), Some(DialogOutcome::Cancelled));
    }

    #[test]
    fn height_is_stable_while_filtering() {
        let items: Vec<String> = (1..=40).map(|i| format!("item {i}")).collect();
        let mut s = Select::new("Pick", items).with_description("one\ntwo");
        let h = s.height(80);
        assert_eq!(h, 4 + 3 + 11 + 4);
        typed(&mut s, "item 3");
        assert_eq!(s.height(80), h);
        assert_eq!(Select::new("Empty", Vec::<String>::new()).height(80), 9);
    }
}
