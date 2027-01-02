//! Dialogs shown in place of the editor, after Pi's extension selector and input (`ui.select`, `ui.input`,
//! `ui.confirm`): [`Select`], [`Input`] and [`Confirm`]. Each is a [`Component`]; the app feeds it keys until
//! [`outcome`](Dialog::outcome) is `Some`, then removes it. No callbacks, no async.
//!
//! The look is Pi's: a rule above and below, the title in accent bold, an optional description, the body, and a
//! line of key hints. A description wraps at the dialog's width; one too long for the screen shows a window of itself,
//! which Page Up and Page Down move, so that the choices and the key hints stay on screen.

mod approval;
mod ask;
mod input;
mod overlay;
mod plan;
mod report;
mod select;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

pub use approval::ApprovalDialog;
pub(crate) use approval::popup::Paint as ApprovalPaint;
pub use ask::AskDialog;
pub use input::Input;
pub use overlay::{Anchor, Margin, OverlayOptions, SizeValue, overlay_rect};
pub use plan::PlanChoice;
pub use report::Report;
pub use select::{Select, SelectItem};

use crate::component::{Component, Handled};
use crate::theme::{Theme, Token};

/// How a dialog ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogOutcome {
    /// [`Select`]: the index of the chosen item in the list given to [`Select::new`].
    Selected(usize),
    /// [`Input`]: the entered text.
    Submitted(String),
    /// [`Confirm`]: yes (`true`) or no.
    Confirmed(bool),
    /// Esc (and, in a [`Report`], Enter or `q`).
    Cancelled,
    /// [`AskDialog`]: every question answered or submitted; the answers come from [`Dialog::into_answers`].
    Answered,
}

/// Any of the dialogs, for an app that shows one at a time.
#[derive(Debug, Clone)]
pub enum Dialog {
    /// A list to pick from.
    Select(Select),
    /// A text shown to read: no answer, Esc closes it.
    Report(Report),
    /// A line of text.
    Input(Input),
    /// Yes or no.
    Confirm(Confirm),
    /// The `ask_user_question` questionnaire.
    Ask(AskDialog),
    /// A tool call that needs the user's leave: allow once, allow for this session, or deny.
    Approval(ApprovalDialog),
    /// A proposed plan's decision: accept, deny or comment.
    Plan(PlanChoice),
}

/// What a question says while the typed keys still go to the prompt.
const TYPING_HOLD: &str = "Still typing: the keys go to your prompt. Pause a second to answer.";
/// [`TYPING_HOLD`] on a narrow screen.
const TYPING_HOLD_SHORT: &str = "Typing to prompt; pause 1 s to answer";

macro_rules! each {
    ($self:ident, $d:ident => $e:expr) => {
        match $self {
            Dialog::Select($d) => $e,
            Dialog::Report($d) => $e,
            Dialog::Input($d) => $e,
            Dialog::Confirm($d) => $e,
            Dialog::Ask($d) => $e,
            Dialog::Approval($d) => $e,
            Dialog::Plan($d) => $e,
        }
    };
}

impl Dialog {
    /// `Some` once the dialog is done.
    pub fn outcome(&self) -> Option<DialogOutcome> {
        each!(self, d => d.outcome())
    }

    /// Whether the prompt area is the editor while this dialog is in front (a plan's feedback box), not the dialog.
    pub fn uses_editor(&self) -> bool {
        matches!(self, Dialog::Plan(plan) if plan.uses_editor())
    }

    /// Whether the last draw could not show all of the description (of a report: all of its rows): Page Up and Page
    /// Down are then the dialog's.
    pub(crate) fn is_cut(&self) -> bool {
        let chrome = match self {
            Dialog::Report(d) => return d.scrolls(),
            Dialog::Approval(d) => &d.chrome,
            Dialog::Confirm(d) => &d.chrome,
            Dialog::Input(d) => &d.chrome,
            Dialog::Select(d) => d.chrome(),
            _ => return false,
        };
        chrome.window.is_some()
    }

    /// Writes [`TYPING_HOLD`] over the row of key hints of the dialog painted in `area`: those keys do not answer yet. A dialog
    /// taller than its area has no such row on screen, and its last row is taken.
    pub(crate) fn render_typing_hold(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let below = match self {
            Dialog::Ask(_) => 1,
            _ => 2,
        };
        // The closing rule is on the last row only when the whole dialog, or its window, fitted.
        let whole = buf[(area.x, area.bottom().saturating_sub(1))].symbol() == "─";
        let below = if whole { below } else { 0 };
        if area.height <= below {
            return;
        }
        let row = Rect::new(area.x, area.bottom() - 1 - below, area.width, 1);
        buf.set_style(row, Style::reset());
        for x in row.left()..row.right() {
            buf[(x, row.y)].set_symbol(" ");
        }
        let text = if usize::from(area.width) > TYPING_HOLD.len() {
            TYPING_HOLD
        } else {
            TYPING_HOLD_SHORT
        };
        let line = Line::styled(text, theme.fg(Token::Warning));
        buf.set_line(row.x + 1, row.y, &line, row.width.saturating_sub(1));
    }

    /// The answers of a finished [`Dialog::Ask`]; `None` for every other dialog and for an abandoned questionnaire.
    pub fn into_answers(self) -> Option<spidair_ask::Answers> {
        match self {
            Dialog::Ask(ask) => ask.into_answers(),
            _ => None,
        }
    }
}

impl Component for Dialog {
    fn height(&mut self, width: u16) -> u16 {
        each!(self, d => d.height(width))
    }
    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        each!(self, d => d.render(area, buf, theme));
    }
    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        each!(self, d => d.handle_key(key))
    }
    fn handle_paste(&mut self, text: &str) -> Handled {
        each!(self, d => d.handle_paste(text))
    }
    fn handle_mouse(&mut self, event: MouseEvent) -> Handled {
        each!(self, d => d.handle_mouse(event))
    }
    fn cursor(&self, area: Rect) -> Option<Position> {
        each!(self, d => d.cursor(area))
    }
}

/// A yes/no question (Pi `ui.confirm(title, message)`): `y`/`n`, or arrows and Enter; Esc cancels.
#[derive(Debug, Clone)]
pub struct Confirm {
    chrome: Chrome,
    yes: bool,
    outcome: Option<DialogOutcome>,
}

impl Confirm {
    /// Asks `title`, explained by `message` (may be empty). "Yes" is highlighted first.
    pub fn new(title: impl Into<String>, message: impl Into<String>) -> Self {
        let message = message.into();
        let chrome = Chrome::new(title, (!message.is_empty()).then_some(message), CONFIRM_HINTS);
        Self {
            chrome,
            yes: true,
            outcome: None,
        }
    }

    /// Asks like [`Confirm::new`], with "No" highlighted first: Enter answers no (for a question whose yes does harm).
    pub fn new_default_no(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            yes: false,
            ..Self::new(title, message)
        }
    }

    /// `Some` once answered or cancelled.
    pub fn outcome(&self) -> Option<DialogOutcome> {
        self.outcome.clone()
    }
}

const CONFIRM_HINTS: &[(&str, &str)] = &[("y/n", "answer"), ("enter", "select"), ("esc", "cancel")];

impl Component for Confirm {
    fn height(&mut self, width: u16) -> u16 {
        self.chrome.height(2, width)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let body = vec![option_row("Yes", self.yes, theme), option_row("No", !self.yes, theme)];
        self.chrome.render(area, buf, theme, Line::default(), body);
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        // Ctrl+Y yanks in the prompt: typed with a chord, a letter is no answer.
        if is_chord(key) {
            return Handled::Ignored;
        }
        if self.chrome.page(key.code) {
            return Handled::Consumed;
        }
        match key.code {
            KeyCode::Char('y' | 'Y') => self.outcome = Some(DialogOutcome::Confirmed(true)),
            KeyCode::Char('n' | 'N') => self.outcome = Some(DialogOutcome::Confirmed(false)),
            KeyCode::Enter => self.outcome = Some(DialogOutcome::Confirmed(self.yes)),
            KeyCode::Esc => self.outcome = Some(DialogOutcome::Cancelled),
            KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                self.yes = !self.yes;
            }
            _ => return Handled::Ignored,
        }
        Handled::Consumed
    }
}

/// A character typed with Ctrl or Alt held: an editing key or a shortcut, never a question's answer.
fn is_chord(key: KeyEvent) -> bool {
    let held = KeyModifiers::CONTROL.union(KeyModifiers::ALT);
    matches!(key.code, KeyCode::Char(_)) && key.modifiers.intersects(held)
}

/// A list row: `→ label` in accent when selected, else `  label`.
fn option_row(label: &str, selected: bool, theme: &Theme) -> Line<'static> {
    if selected {
        Line::from(vec![
            Span::styled("→ ", theme.fg(Token::Accent)),
            Span::styled(label.to_owned(), theme.fg(Token::Accent)),
        ])
    } else {
        Line::from(vec![
            Span::raw("  "),
            Span::styled(label.to_owned(), theme.fg(Token::Text)),
        ])
    }
}

/// Paints `lines` from the top of `area`. The first and last rows are rules and span the full width, as do the rows
/// `flush` names; everything else gets Pi's one column of padding.
fn paint(area: Rect, buf: &mut Buffer, lines: &[Line<'_>], flush: &[usize]) {
    for (i, line) in lines.iter().enumerate() {
        let Some(y) = u16::try_from(i).ok().filter(|&i| i < area.height) else {
            break;
        };
        let pad = u16::from(i != 0 && i + 1 != lines.len() && !flush.contains(&i));
        buf.set_line(area.x + pad, area.y + y, line, area.width.saturating_sub(pad));
    }
}

/// A row of key hints: each key dim, what it does in the text colour.
fn hints(hints: &[(&'static str, &'static str)], theme: &Theme) -> Line<'static> {
    let mut spans = Vec::new();
    for (i, (key, what)) in hints.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(*key, theme.fg(Token::Dim)));
        spans.push(Span::styled(format!(" {what}"), theme.fg(Token::Muted)));
    }
    Line::from(spans)
}

/// Everything around a dialog body: rules, title, description, a gap line (blank or a status such as the filter)
/// and the key hints.
#[derive(Debug, Clone)]
struct Chrome {
    title: String,
    description: Option<String>,
    /// The description holds a unified diff: from its first hunk on, its lines have the colours of a diff.
    diff: bool,
    hints: &'static [(&'static str, &'static str)],
    /// The first description row of the window, when not all of them fit.
    top: usize,
    /// The description rows the last draw showed, when it could not show all of them.
    window: Option<usize>,
    /// The row of the first body line at the last draw that used a window.
    cut_body_row: u16,
}

/// A row of a description. An address row starts at the left edge and takes the whole width, so that the terminal's own
/// selection copies an address with no blanks inside.
struct Row {
    text: String,
    address: bool,
    token: Token,
}

/// The colour of `line` of a unified diff.
fn diff_token(line: &str) -> Token {
    match line.as_bytes().first() {
        Some(b'+') => Token::ToolDiffAdded,
        Some(b'-') => Token::ToolDiffRemoved,
        Some(b'@') => Token::Dim,
        _ => Token::ToolDiffContext,
    }
}

/// The lines of `text`, each wrapped to a dialog `width` columns wide.
fn wrapped(text: &str, width: u16) -> impl Iterator<Item = String> {
    let columns = usize::from(width.saturating_sub(2)).max(1);
    let rows = text
        .lines()
        .flat_map(move |line| crate::markdown::wrap(&[Span::raw(line.to_owned())], columns));
    rows.map(|row| row.iter().map(|span| span.content.as_ref()).collect())
}

/// Most rows a wrapped title takes.
const MAX_WRAPPED: usize = 14;

impl Chrome {
    fn new(
        title: impl Into<String>,
        description: Option<String>,
        hints: &'static [(&'static str, &'static str)],
    ) -> Self {
        Self {
            title: title.into(),
            description,
            diff: false,
            hints,
            top: 0,
            window: None,
            cut_body_row: 0,
        }
    }

    /// The description in rows of a `width` dialog. Every line is wrapped, however long the description is: what is
    /// approved must be readable to its end, and the window keeps the choices on screen.
    fn rows(&self, width: u16) -> Vec<Row> {
        let Some(description) = &self.description else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        let mut in_diff = false;
        for line in description.lines() {
            in_diff |= self.diff && line.starts_with("@@ ");
            let token = if in_diff { diff_token(line) } else { Token::Text };
            // A tab has no width in the terminal's cells.
            let line = line.replace('\t', "    ");
            let address = line.starts_with("http://") || line.starts_with("https://");
            let wrapped: Vec<String> = if address {
                crate::text::hard_wrap(&line, usize::from(width))
            } else {
                // Not the title's wrap: that one drops a line's indentation, which a diff needs.
                let room = usize::from(width.saturating_sub(2));
                let wrapped = crate::text::wrap(&Line::raw(line), room);
                wrapped.iter().map(ToString::to_string).collect()
            };
            rows.extend(wrapped.into_iter().map(|text| Row { text, address, token }));
        }
        rows
    }

    /// The rows of the title at `width`: a question is read to its end (the cost it names stands last).
    fn title_lines(&self, width: u16) -> Vec<String> {
        wrapped(&self.title, width).take(MAX_WRAPPED).collect()
    }

    /// Row of the first body line, relative to the top of a `width` dialog.
    fn body_row(&self, width: u16) -> u16 {
        if self.window.is_some() {
            return self.cut_body_row;
        }
        let title = self.title_lines(width).len().max(1);
        let description = match self.rows(width).len() {
            0 => 0,
            rows => rows + 1,
        };
        u16::try_from(title + description).unwrap_or(u16::MAX).saturating_add(3)
    }

    /// Height with `body` rows: rule, blank, title, (blank, description), gap, body, blank, hints, blank, rule.
    fn height(&self, body: u16, width: u16) -> u16 {
        self.body_row(width).saturating_add(body).saturating_add(4)
    }

    /// Page Up and Page Down move the window of a description that does not fit; false for any other key, and when
    /// all of it shows.
    fn page(&mut self, code: KeyCode) -> bool {
        let Some(window) = self.window else {
            return false;
        };
        match code {
            KeyCode::PageUp => self.top = self.top.saturating_sub(window),
            KeyCode::PageDown => self.top = self.top.saturating_add(window),
            _ => return false,
        }
        true
    }

    /// Paints the chrome around `body` and returns the row (from the top of `area`) of the body's first line.
    fn render(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        theme: &Theme,
        gap: Line<'static>,
        body: Vec<Line<'static>>,
    ) -> u16 {
        let rule = Line::styled("─".repeat(usize::from(area.width)), theme.fg(Token::Border));
        let style = theme.fg(Token::Accent).add_modifier(Modifier::BOLD);
        let mut title: Vec<Line<'static>> = self
            .title_lines(area.width)
            .into_iter()
            .map(|l| Line::styled(l, style))
            .collect();
        if title.is_empty() {
            title.push(Line::default());
        }
        let mut lines = vec![rule.clone(), Line::default()];
        lines.extend(title);
        let mut flush = Vec::new();
        self.window = None;
        let mut rows = self.rows(area.width);
        if !rows.is_empty() {
            let total = rows.len();
            // Under the description: gap, body, blank, hints, blank, rule; above it one blank.
            let room = usize::from(area.height).saturating_sub(lines.len() + 1 + body.len() + 5);
            let mut position = None;
            if total > room {
                // One row says where the window is.
                let shown = room.saturating_sub(1).max(1);
                self.top = self.top.min(total - shown);
                self.window = Some(shown);
                rows = rows.split_off(self.top);
                rows.truncate(shown);
                let at = format!("lines {}-{} of {total} · PgUp/PgDn", self.top + 1, self.top + shown);
                position = Some(Line::styled(at, theme.fg(Token::Muted)));
            }
            lines.push(Line::default());
            let first = lines.len();
            flush.extend(
                rows.iter()
                    .enumerate()
                    .filter(|(_, row)| row.address)
                    .map(|(i, _)| first + i),
            );
            lines.extend(rows.into_iter().map(|row| Line::styled(row.text, theme.fg(row.token))));
            lines.extend(position);
        }
        lines.push(gap);
        self.cut_body_row = u16::try_from(lines.len()).unwrap_or(u16::MAX);
        lines.extend(body);
        lines.extend([Line::default(), self.hint_line(theme), Line::default(), rule]);
        paint(area, buf, &lines, &flush);
        self.cut_body_row
    }

    fn hint_line(&self, theme: &Theme) -> Line<'static> {
        hints(self.hints, theme)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The question before a costly request was cut before the cost, at 130 columns too.
    #[test]
    fn a_long_question_is_read_to_its_end() {
        let title = "The first request re-writes about 50000 tokens, about $0.31.";
        let mut d = Confirm::new(title, "");
        for width in [130, 30] {
            let area = Rect::new(0, 0, width, d.height(width));
            let mut buf = Buffer::empty(area);
            d.render(area, &mut buf, &Theme::default());
            let text: String = buf.content().iter().map(ratatui::buffer::Cell::symbol).collect();
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                text.contains(title) && text.contains("Yes") && text.contains("No"),
                "{width}: {text}"
            );
        }
    }

    use crossterm::event::KeyModifiers;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn a_long_title_is_whole_on_a_narrow_screen_and_the_height_counts_its_rows() {
        let title =
            "The provider cache expired (idle 5.9 h). Sending now re-sends ~812k tokens (about $2.44).\nCompact first?";
        let mut dialog = Dialog::Select(Select::new(title, ["Send as is", "Cancel"]));
        let short = Dialog::Select(Select::new("Short", ["Send as is", "Cancel"])).height(40);
        let height = dialog.height(40);
        assert_eq!(height, short + 4, "three rows, a blank one and the second line");
        let area = Rect::new(0, 0, 40, height);
        let mut buf = Buffer::empty(area);
        dialog.render(area, &mut buf, &Theme::default());
        let rows: Vec<String> = (0..height)
            .map(|y| {
                (0..40)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim()
                    .to_owned()
            })
            .collect();
        let words = rows.join(" ").split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(words.contains(&title.replace('\n', " ")), "{rows:#?}");
        assert!(
            rows.iter().any(|row| row == "Compact first?"),
            "a line of its own: {rows:#?}"
        );
        assert!(
            rows[usize::from(height) - 1].starts_with('─'),
            "the last rule is drawn: {rows:#?}"
        );
    }

    /// The first line is the heading, the rest explains it in the text colour.
    #[test]
    fn only_the_first_line_of_a_question_is_its_heading() {
        let theme = Theme::default();
        let mut dialog = Select::new("It costs $2\nBecause it is long.", ["Send\tnow", "Not now"]);
        let area = Rect::new(0, 0, 40, dialog.height(40));
        let mut buf = Buffer::empty(area);
        dialog.render(area, &mut buf, &theme);
        assert_eq!(buf[(1, 2)].fg, theme.color(Token::Accent));
        assert_eq!((buf[(1, 4)].symbol(), buf[(1, 4)].fg), ("B", theme.color(Token::Text)));
        let row = |y| (0..40).map(|x| buf[(x, y)].symbol()).collect::<String>();
        assert_eq!(
            row(6).trim(),
            "→ Send     now",
            "what follows a tab is the choice's description"
        );
    }

    /// The change an approval asks about is read by its colours; a command that prints `@@` is no diff.
    #[test]
    fn the_diff_of_an_edit_has_the_colours_of_a_diff() {
        let theme = Theme::default();
        let colour = |tool: &str| {
            let mut dialog = ApprovalDialog::new(&spidair_approve::AskRequest {
                tool: tool.into(),
                pattern: String::new(),
                summary: String::new(),
                detail: "a.rs:\n@@ -1 +1 @@\n-old\n+new".into(),
                offers_session: false,
                deny_focused: false,
                rule: None,
            });
            let area = Rect::new(0, 0, 40, dialog.height(40));
            let mut buf = Buffer::empty(area);
            dialog.render(area, &mut buf, &theme);
            [5, 6, 7].map(|y| buf[(1, y)].fg)
        };
        let diff = [Token::Dim, Token::ToolDiffRemoved, Token::ToolDiffAdded].map(|token| theme.color(token));
        assert_eq!(colour("edit"), diff);
        assert_eq!(colour("bash"), [theme.color(Token::Text); 3]);
    }

    /// Page Up and Page Down are the question's as soon as its text does not fit.
    #[test]
    fn a_question_that_is_cut_says_so() {
        let text = format!("It costs $2\n{}", "because it is long ".repeat(40));
        let mut dialog = Dialog::Select(Select::new(text, ["Send now", "Not now"]));
        for (height, cut) in [(dialog.height(40), false), (12, true)] {
            let area = Rect::new(0, 0, 40, height);
            dialog.render(area, &mut Buffer::empty(area), &Theme::default());
            assert_eq!(dialog.is_cut(), cut, "{height} rows");
        }
    }

    #[test]
    fn confirm_keys() {
        let cases = [
            (vec![KeyCode::Char('y')], DialogOutcome::Confirmed(true)),
            (vec![KeyCode::Char('N')], DialogOutcome::Confirmed(false)),
            (vec![KeyCode::Enter], DialogOutcome::Confirmed(true)),
            (vec![KeyCode::Down, KeyCode::Enter], DialogOutcome::Confirmed(false)),
            (
                vec![KeyCode::Tab, KeyCode::Left, KeyCode::Enter],
                DialogOutcome::Confirmed(true),
            ),
            (vec![KeyCode::Esc], DialogOutcome::Cancelled),
        ];
        for (keys, want) in cases {
            let mut c = Dialog::Confirm(Confirm::new("Delete?", ""));
            assert_eq!(c.outcome(), None);
            for k in keys {
                assert_eq!(c.handle_key(key(k)), Handled::Consumed);
            }
            assert_eq!(c.outcome(), Some(want));
        }
        let mut c = Confirm::new("Delete?", "really");
        assert_eq!(c.handle_key(key(KeyCode::Char('x'))), Handled::Ignored);
        assert_eq!(c.handle_paste("y"), Handled::Ignored);
        assert_eq!(c.height(40), 12);
    }
}
