//! The command-name list above the editor (Pi's autocomplete menu for `/rename`): open while the cursor is in a `/rename`
//! token that has no space yet, and the name has matches. A token at the start of the line lists every command; one
//! after whitespace (an inline command, see [`inline`](super::inline)) lists the inline ones only.
//!
//! Keys while it is open: Up and Down move the highlight (wrapping, as Pi does), Tab fills in the highlighted name
//! with a trailing space, Enter fills it in and submits it, Esc closes the list until the text changes. Other keys
//! are not its business. The app reads the result of Tab or Enter with [`Completion::take_accept`], which says which
//! part of the text the name replaces.

use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::{Command, TABLE};
use crate::component::{Component, Handled};
use crate::text::{self, slice_or_empty};
use crate::theme::{Theme, Token};

/// Rows of the list window (Pi's `autocompleteMaxVisible` default).
const MAX_VISIBLE: usize = 5;

/// What Tab or Enter on the list asks the editor to do. `token` is the byte range of the `/rename` being completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Accept {
    /// Tab: the token becomes `/rename` followed by a space (so the list closes), and the arguments come next.
    Fill {
        /// The command's name.
        name: &'static str,
        /// The `/rename` being completed, as its byte range in the editor text.
        token: Range<usize>,
    },
    /// Enter: the token becomes `/rename` and the line is submitted.
    Submit {
        /// The command's name.
        name: &'static str,
        /// The `/rename` being completed, as its byte range in the editor text.
        token: Range<usize>,
    },
}

/// The command-name list. The app calls [`set_text`](Completion::set_text) with the editor text and cursor after each
/// change.
#[derive(Debug, Default)]
pub struct Completion {
    /// The editor text the list was computed for.
    text: String,
    /// The cursor's byte offset in `text` the list was computed for.
    cursor: usize,
    /// The `/rename` the list completes: its byte range in `text`.
    token: Range<usize>,
    /// Commands that match the typed name, best first; empty when the list is closed.
    matches: Vec<&'static Command>,
    /// Highlighted position in `matches`.
    selected: usize,
    /// Up or Down moved the highlight: the operator chose the name.
    chosen: bool,
    /// Esc closed the list for this text.
    hidden: bool,
    /// Tab or Enter waiting for the app.
    accept: Option<Accept>,
}

impl Completion {
    /// Recomputes the list for the editor's `text` and the cursor at byte `cursor`. Cheap when neither changed.
    pub fn set_text(&mut self, text: &str, cursor: usize) {
        if text == self.text && cursor == self.cursor {
            return;
        }
        if text != self.text {
            self.hidden = false;
        }
        text.clone_into(&mut self.text);
        self.cursor = cursor;
        self.selected = 0;
        self.chosen = false;
        (self.token, self.matches) = match name_token(text, cursor) {
            Some((token, typed)) => {
                let at_start = token.start == 0;
                (token, filter(typed, at_start))
            }
            None => (0..0, Vec::new()),
        };
    }

    /// Closes the list until the text changes, as Esc does.
    pub fn hide(&mut self) {
        self.hidden = true;
    }

    /// True while the list is shown.
    pub fn is_open(&self) -> bool {
        !self.hidden && !self.matches.is_empty()
    }

    /// The Tab or Enter result, once: the app applies it to the editor.
    pub fn take_accept(&mut self) -> Option<Accept> {
        self.accept.take()
    }

    /// Visible window of `matches`: first index and end (exclusive), keeping the highlight in view.
    fn window(&self) -> (usize, usize) {
        list_window(self.selected, self.matches.len())
    }

    fn lines(&self, theme: &Theme) -> Vec<Line<'static>> {
        let (start, end) = self.window();
        let rows: Vec<ListRow> = self.matches[start..end]
            .iter()
            .map(|c| ListRow {
                name: c.name.to_owned(),
                detail: c.summary(),
            })
            .collect();
        let len = self.matches.len();
        list_lines(&rows, self.selected, (len, len), theme)
    }
}

/// One row of a list above the editor: what is taken, and what is said about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListRow {
    pub(crate) name: String,
    pub(crate) detail: String,
}

/// The rows of `len` a list above the editor shows with row `selected` highlighted: the first and the end (exclusive).
pub(crate) fn list_window(selected: usize, len: usize) -> (usize, usize) {
    let start = selected
        .saturating_sub(MAX_VISIBLE / 2)
        .min(len.saturating_sub(MAX_VISIBLE));
    (start, (start + MAX_VISIBLE).min(len))
}

/// The height of a list of `len` rows that stand for `total` matches: its window, and the count when there is more.
pub(crate) fn list_height(len: usize, total: usize) -> u16 {
    let shown = len.min(MAX_VISIBLE);
    u16::try_from(shown + usize::from(total > shown)).unwrap_or(u16::MAX)
}

/// The lines of a list above the editor, the one look of them all: `rows` are the ones in the window ([`list_window`]) of a
/// list of `len` rows that stand for `total` matches, and the row `selected` is marked.
pub(crate) fn list_lines(
    rows: &[ListRow],
    selected: usize,
    (len, total): (usize, usize),
    theme: &Theme,
) -> Vec<Line<'static>> {
    let (start, _) = list_window(selected, len);
    let column = rows.iter().map(|row| text::width(&row.name)).max().unwrap_or(0) + 2;
    let mut lines: Vec<Line<'static>> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let (mark, name) = if start + i == selected {
                (Span::styled("→ ", theme.fg(Token::Accent)), theme.fg(Token::Accent))
            } else {
                (Span::raw("  "), theme.fg(Token::Text))
            };
            Line::from(vec![
                mark,
                Span::styled(row.name.clone(), name),
                Span::raw(" ".repeat(column.saturating_sub(text::width(&row.name)))),
                Span::styled(row.detail.clone(), theme.fg(Token::Muted)),
            ])
        })
        .collect();
    if total > rows.len() {
        let info = format!("  ({}/{total})", selected + 1);
        lines.push(Line::styled(info, theme.fg(Token::Muted)));
    }
    lines
}

/// Draws the lines of a list in `area`, as many as fit.
pub(crate) fn draw_list(lines: &[Line<'static>], area: Rect, buf: &mut Buffer) {
    for (line, y) in lines.iter().zip(area.y..area.y.saturating_add(area.height)) {
        buf.set_line(area.x, y, line, area.width);
    }
}

impl Component for Completion {
    fn height(&mut self, _width: u16) -> u16 {
        if !self.is_open() {
            return 0;
        }
        list_height(self.matches.len(), self.matches.len())
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        if !self.is_open() {
            return;
        }
        draw_list(&self.lines(theme), area, buf);
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        if !self.is_open() {
            return Handled::Ignored;
        }
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let len = self.matches.len();
        let name = self.matches[self.selected].name;
        // Mid-line a `/` is often only a slash (`df -h /`): there Enter takes a name that was typed whole or chosen with
        // the arrows, and otherwise sends the line as it is.
        let meant = self.token.start == 0
            || self.chosen
            || slice_or_empty(&self.text, self.token.start + 1..self.token.end) == name;
        match key.code {
            KeyCode::Up => {
                self.selected = if self.selected == 0 { len - 1 } else { self.selected - 1 };
                self.chosen = true;
            }
            KeyCode::Down => {
                self.selected = (self.selected + 1) % len;
                self.chosen = true;
            }
            KeyCode::Tab if plain => {
                self.accept = Some(Accept::Fill {
                    name,
                    token: self.token.clone(),
                });
            }
            // Enter alone: Shift+Enter is the editor's newline, with the list open too.
            KeyCode::Enter if key.modifiers.is_empty() && meant => {
                self.accept = Some(Accept::Submit {
                    name,
                    token: self.token.clone(),
                });
            }
            KeyCode::Esc => self.hidden = true,
            _ => return Handled::Ignored,
        }
        Handled::Consumed
    }
}

/// The `/rename` token the cursor is in, when the list is open for it: its byte range (from the slash to the end of the
/// name) and the name typed so far. The cursor must sit after the slash, the name must run to the end of the text or to
/// whitespace, and a bare `/` counts only at the end of the text.
fn name_token(text: &str, cursor: usize) -> Option<(Range<usize>, &str)> {
    let head = slice_or_empty(text, ..cursor);
    // The scan stops one past the longest name: a run of name characters that long matches no command, and a pasted
    // word must not cost a walk over the whole prompt on every key.
    let name_start = match head
        .char_indices()
        .rev()
        .take(MAX_NAME_CHARS + 1)
        .find(|(_, c)| !is_name_char(*c))
    {
        Some((i, c)) => i + c.len_utf8(),
        None if head.chars().rev().take(MAX_NAME_CHARS + 1).count() > MAX_NAME_CHARS => return None,
        None => 0,
    };
    // The character before the name must be the slash itself; anything else (`»`, a letter) is not a command. Step back
    // by that character's real width: a multi-byte one ends the token instead of splitting it.
    if !slice_or_empty(head, ..name_start).ends_with('/') {
        return None;
    }
    let slash = name_start - 1;
    if !slice_or_empty(text, ..slash)
        .chars()
        .next_back()
        .is_none_or(char::is_whitespace)
    {
        return None;
    }
    let tail = slice_or_empty(text, cursor..);
    let end = cursor + tail.find(|c| !is_name_char(c)).unwrap_or(tail.len());
    let after = slice_or_empty(text, end..);
    if !(after.is_empty() || after.starts_with(char::is_whitespace)) {
        return None;
    }
    let typed = slice_or_empty(text, name_start..end);
    (!typed.is_empty() || end == text.len()).then_some((slash..end, typed))
}

/// The length in characters of the longest command name (a test keeps it so); a longer typed name matches none.
const MAX_NAME_CHARS: usize = 16;

/// The characters a command name is made of.
fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-'
}

/// Commands matching `query` (case-insensitive), best first; all of them for an empty query, in table order. At the
/// start of the line every command is offered; mid-line only the inline ones, the others would stay text.
fn filter(query: &str, at_start: bool) -> Vec<&'static Command> {
    let pool = TABLE.iter().filter(|c| at_start || c.inline);
    if query.is_empty() {
        return pool.collect();
    }
    let query: Vec<char> = query.to_lowercase().chars().collect();
    let mut scored: Vec<(i64, &'static Command)> = pool
        .filter_map(|c| {
            let name: Vec<char> = c.name.to_lowercase().chars().collect();
            fuzzy_score(&query, &name).map(|score| (score, c))
        })
        .collect();
    scored.sort_by_key(|&(score, _)| score);
    scored.into_iter().map(|(_, c)| c).collect()
}

/// Pi's fuzzy match (`fuzzyMatch` in pi-tui): the query's characters must occur in `text` in order. Lower is better.
/// Scores are in tenths, so Pi's fractional column penalty stays an integer.
fn fuzzy_score(query: &[char], text: &[char]) -> Option<i64> {
    if query.len() > text.len() {
        return None;
    }
    // Greedy alignment: each character at its first occurrence after the previous one.
    let mut positions = Vec::with_capacity(query.len());
    let mut from = 0;
    for q in query {
        let i = from + text[from..].iter().position(|t| t == q)?;
        positions.push(i);
        from = i + 1;
    }
    let mut score = score_positions(text, &positions);
    // The greedy alignment can scatter the query; also score every contiguous occurrence and keep the best.
    for start in 0..=text.len() - query.len() {
        if text[start..start + query.len()] == *query {
            for (k, p) in positions.iter_mut().enumerate() {
                *p = start + k;
            }
            score = score.min(score_positions(text, &positions));
        }
    }
    if query == text {
        score -= 1000;
    }
    Some(score)
}

/// Pi's `scorePositions`: consecutive matches and word starts score better, gaps and late matches worse.
fn score_positions(text: &[char], positions: &[usize]) -> i64 {
    let mut score: i64 = 0;
    let mut last: i64 = -1;
    let mut consecutive: i64 = 0;
    for &p in positions {
        let i = i64::try_from(p).unwrap_or(i64::MAX);
        if last == i - 1 {
            consecutive += 1;
            score -= consecutive * 50;
        } else {
            consecutive = 0;
            if last >= 0 {
                score += (i - last - 1) * 20;
            }
        }
        let word_start = p == 0 || text[p - 1].is_whitespace() || "-_./:".contains(text[p - 1]);
        if word_start {
            score -= 100;
        }
        score += i;
        last = i;
    }
    score
}

#[cfg(test)]
mod tests {
    use super::name_token;

    #[test]
    fn a_multi_byte_character_before_the_name_is_not_split() {
        // The operator's draft: `»` (two bytes) right before a word made the token start mid-character and panic.
        for text in ["»restart", "a »rename x", "»", "é/x", "»/rename"] {
            for cursor in (0..=text.len()).filter(|&c| text.is_char_boundary(c)) {
                let _ = name_token(text, cursor);
            }
        }
        assert_eq!(name_token("»restart", "»restart".len()), None);
        assert_eq!(name_token("/rena", 5), Some((0..5, "rena")));
        assert_eq!(name_token("go /re", 6), Some((3..6, "re")));
    }

    use super::*;
    use crossterm::event::KeyEvent;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn names(c: &Completion) -> Vec<&'static str> {
        names_of(&c.matches)
    }

    fn names_of(commands: &[&'static Command]) -> Vec<&'static str> {
        commands.iter().map(|c| c.name).collect()
    }

    fn score(q: &str, t: &str) -> Option<i64> {
        let q: Vec<char> = q.chars().collect();
        let t: Vec<char> = t.chars().collect();
        fuzzy_score(&q, &t)
    }

    #[test]
    fn name_token_is_the_slash_name_the_cursor_is_in() {
        assert_eq!(name_token("/", 1), Some((0..1, "")));
        assert_eq!(name_token("/qu", 3), Some((0..3, "qu")));
        assert_eq!(name_token("/qu", 2), Some((0..3, "qu")));
        assert_eq!(name_token("/qu ", 4), None);
        assert_eq!(name_token("/qu\nx", 4), None);
        assert_eq!(name_token("qu", 2), None);
        assert_eq!(name_token("", 0), None);
        assert_eq!(name_token("/ x", 1), None);
        assert_eq!(name_token("/loop/x", 5), None);
        assert_eq!(name_token("a/lo", 4), None);
        assert_eq!(name_token("use /lo until", 7), Some((4..7, "lo")));
        assert_eq!(name_token("use /lo until", 5), Some((4..7, "lo")));
        assert_eq!(name_token("use /", 5), Some((4..5, "")));
    }

    #[test]
    fn name_token_gives_up_on_a_name_longer_than_every_command() {
        assert!(TABLE.iter().all(|c| c.name.chars().count() <= MAX_NAME_CHARS));
        let long = format!("/{}", "x".repeat(MAX_NAME_CHARS + 1));
        assert_eq!(name_token(&long, long.len()), None);
        let name = "x".repeat(MAX_NAME_CHARS);
        let longest = format!("/{name}");
        assert_eq!(
            name_token(&longest, longest.len()),
            Some((0..longest.len(), name.as_str()))
        );
        // A long word before the command does not change the command's name: the scan stops at the name's start.
        let pasted = format!("{} /qu", "x".repeat(100_000));
        assert_eq!(name_token(&pasted, pasted.len()), Some((100_001..pasted.len(), "qu")));
    }

    #[test]
    fn fuzzy_matches_subsequences_only() {
        assert!(score("qt", "quit").is_some());
        assert!(score("tq", "quit").is_none());
        assert!(score("quitx", "quit").is_none());
        // a prefix scores better than a scattered match
        assert!(score("qu", "quit").unwrap() < score("qi", "quit").unwrap());
        // the exact name is the best of all
        assert!(score("quit", "quit").unwrap() < score("qui", "quit").unwrap());
    }

    #[test]
    fn filter_orders_by_score_and_keeps_table_order_when_empty() {
        assert_eq!(
            names_of(&filter("", true)),
            vec![
                "settings",
                "model",
                "thinking",
                "export",
                "import",
                "import-providers",
                "mcp",
                "share",
                "bug",
                "copy",
                "rename",
                "session",
                "changelog",
                "hotkeys",
                "fork",
                "clone",
                "trust",
                "login",
                "logout",
                "reload",
                "restart",
                "quit",
                "swarm",
                "leads",
                "usage",
                "update",
                "new",
                "resume",
                "skills",
                "tree",
                "revert",
                "compact",
                "rewind",
                "todo",
                "afk",
                "auto-compact",
                "plan",
                "loop",
                "edit"
            ]
        );
        // Best score first; equal scores (the three that start with "lo") keep the table order.
        assert_eq!(
            names_of(&filter("lo", true)),
            vec!["login", "logout", "loop", "clone", "reload", "changelog"]
        );
        assert!(filter("zz", true).is_empty());
        assert_eq!(filter("QUIT", true)[0].name, "quit");
    }

    #[test]
    fn opens_on_slash_and_closes_on_space() {
        let mut c = Completion::default();
        assert!(!c.is_open());
        c.set_text("/", 1);
        assert!(c.is_open());
        assert_eq!(
            names(&c),
            vec![
                "settings",
                "model",
                "thinking",
                "export",
                "import",
                "import-providers",
                "mcp",
                "share",
                "bug",
                "copy",
                "rename",
                "session",
                "changelog",
                "hotkeys",
                "fork",
                "clone",
                "trust",
                "login",
                "logout",
                "reload",
                "restart",
                "quit",
                "swarm",
                "leads",
                "usage",
                "update",
                "new",
                "resume",
                "skills",
                "tree",
                "revert",
                "compact",
                "rewind",
                "todo",
                "afk",
                "auto-compact",
                "plan",
                "loop",
                "edit"
            ]
        );
        c.set_text("/quit ", 6);
        assert!(!c.is_open());
        c.set_text("hello", 5);
        assert!(!c.is_open());
        c.set_text("/zz", 3);
        assert!(!c.is_open());
    }

    #[test]
    fn height_is_the_window_plus_scroll_info() {
        let mut c = Completion::default();
        assert_eq!(c.height(40), 0);
        c.set_text("/", 1);
        // five rows of the window and the "(1/6)" count
        assert_eq!(c.height(40), 6);
    }

    #[test]
    fn tab_and_enter_accept_the_highlighted_name() {
        let mut c = Completion::default();
        c.set_text("/q", 2);
        assert_eq!(c.handle_key(key(KeyCode::Tab)), Handled::Consumed);
        assert_eq!(
            c.take_accept(),
            Some(Accept::Fill {
                name: "quit",
                token: 0..2
            })
        );
        assert_eq!(c.take_accept(), None);
        assert_eq!(c.handle_key(key(KeyCode::Enter)), Handled::Consumed);
        assert_eq!(
            c.take_accept(),
            Some(Accept::Submit {
                name: "quit",
                token: 0..2
            })
        );
    }

    #[test]
    fn esc_hides_until_the_text_changes() {
        let mut c = Completion::default();
        c.set_text("/", 1);
        assert_eq!(c.handle_key(key(KeyCode::Esc)), Handled::Consumed);
        assert!(!c.is_open());
        assert_eq!(c.handle_key(key(KeyCode::Tab)), Handled::Ignored);
        c.set_text("/", 1);
        assert!(!c.is_open());
        c.set_text("/q", 2);
        assert!(c.is_open());
    }

    #[test]
    fn other_keys_and_closed_list_are_ignored() {
        let mut c = Completion::default();
        assert_eq!(c.handle_key(key(KeyCode::Up)), Handled::Ignored);
        c.set_text("/", 1);
        assert_eq!(c.handle_key(key(KeyCode::Char('x'))), Handled::Ignored);
        assert_eq!(c.handle_key(key(KeyCode::Left)), Handled::Ignored);
        let ctrl_tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::CONTROL);
        assert_eq!(c.handle_key(ctrl_tab), Handled::Ignored);
    }

    #[test]
    fn up_and_down_wrap_around() {
        let mut c = Completion::default();
        c.set_text("/", 1);
        let len = TABLE.len();
        assert_eq!(c.handle_key(key(KeyCode::Up)), Handled::Consumed);
        assert_eq!(c.selected, len - 1);
        assert_eq!(c.handle_key(key(KeyCode::Down)), Handled::Consumed);
        assert_eq!(c.selected, 0);
    }

    #[test]
    fn window_follows_the_highlight() {
        let mut c = Completion {
            matches: TABLE.iter().cycle().take(12).collect(),
            ..Completion::default()
        };
        assert_eq!(c.window(), (0, MAX_VISIBLE));
        c.selected = 11;
        assert_eq!(c.window(), (12 - MAX_VISIBLE, 12));
        c.selected = 6;
        assert_eq!(c.window(), (4, 9));
        assert_eq!(c.height(40), 6);
    }

    #[test]
    fn renders_name_summary_and_scroll_info() {
        let theme = Theme::default();
        let c = Completion {
            matches: TABLE.iter().cycle().take(7).collect(),
            ..Completion::default()
        };
        let lines = c.lines(&theme);
        assert_eq!(lines.len(), MAX_VISIBLE + 1);
        let first: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(first.starts_with("→ settings"), "{first}");
        assert!(first.ends_with("Open settings menu"), "{first}");
        let last: String = lines[MAX_VISIBLE].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(last, "  (1/7)");
    }

    #[test]
    fn render_writes_only_inside_the_area() {
        let theme = Theme::default();
        let mut c = Completion::default();
        c.set_text("/", 1);
        let area = Rect::new(0, 0, 30, 1);
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 2));
        c.render(area, &mut buf, &theme);
        let row0: String = (0..30).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(row0.starts_with("→ settings"));
        let row1: String = (0..30).map(|x| buf[(x, 1)].symbol()).collect();
        assert_eq!(row1, " ".repeat(30), "nothing below the area");
        let mut closed = Buffer::empty(area);
        Completion::default().render(area, &mut closed, &theme);
        assert_eq!(closed[(0, 0)].symbol(), " ");
    }

    #[test]
    fn non_matching_list_renders_nothing_and_zero_height_clips() {
        let theme = Theme::default();
        let mut c = Completion::default();
        c.set_text("/", 1);
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 1));
        c.render(Rect::new(0, 0, 10, 0), &mut buf, &theme);
        assert_eq!(buf[(0, 0)].symbol(), " ");
        assert_eq!(
            c.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)),
            Handled::Ignored
        );
        c.set_text("/zz", 3);
        c.render(Rect::new(0, 0, 10, 1), &mut buf, &theme);
        let row: String = (0..10).map(|x| buf[(x, 0)].symbol()).collect();
        assert_eq!(row, " ".repeat(10), "no match, nothing drawn");
    }

    /// The list as drawn on 80 columns, each row cut to its mark and its first word.
    fn drawn(c: &mut Completion) -> Vec<String> {
        let area = Rect::new(0, 0, 80, c.height(80));
        let mut buf = Buffer::empty(area);
        c.render(area, &mut buf, &Theme::default());
        (0..area.height)
            .map(|y| {
                let mark: String = (0..2).map(|x| buf[(x, y)].symbol()).collect();
                let rest: String = (2..80).map(|x| buf[(x, y)].symbol()).collect();
                format!("{mark}{}", rest.split(' ').next().unwrap())
            })
            .collect()
    }

    fn typed(text: &str) -> Completion {
        let mut c = Completion::default();
        c.set_text(text, text.len());
        c
    }

    /// What is typed matches at the start of a word of a name before it matches inside one (lower is better).
    #[test]
    fn a_match_that_starts_a_word_ranks_before_one_inside_a_word() {
        let score = |name: &str| fuzzy_score(&['b'], &name.chars().collect::<Vec<_>>());
        assert!(score("a-b") < score("aab"), "{:?} {:?}", score("a-b"), score("aab"));
    }

    #[test]
    fn a_list_that_fits_shows_every_match_one_highlight_and_no_count() {
        let mut c = typed("/co");
        assert_eq!(
            drawn(&mut c),
            ["→ copy", "  compact", "  auto-compact", "  clone", "  changelog"]
        );
        assert_eq!(drawn(&mut typed("/afk")), ["→ afk"]);
    }

    #[test]
    fn the_end_of_a_long_list_still_shows_the_count() {
        let mut c = typed("/");
        c.handle_key(key(KeyCode::Up));
        assert_eq!(
            drawn(&mut c),
            ["  afk", "  auto-compact", "  plan", "  loop", "→ edit", "  (39/39)"]
        );
    }

    #[test]
    fn up_goes_back_one_row_and_enter_runs_the_highlighted_command() {
        let mut c = typed("/co");
        for code in [KeyCode::Down, KeyCode::Down, KeyCode::Up] {
            c.handle_key(key(code));
        }
        assert_eq!(
            drawn(&mut c),
            ["  copy", "→ compact", "  auto-compact", "  clone", "  changelog"]
        );
        // The app hands the same text over again before a key: the highlight stays.
        c.set_text("/co", 3);
        c.handle_key(key(KeyCode::Enter));
        assert_eq!(
            c.take_accept(),
            Some(Accept::Submit {
                name: "compact",
                token: 0..3
            })
        );
    }

    #[test]
    fn deleting_the_character_under_the_cursor_updates_the_list() {
        // Delete changes the text and leaves the cursor where it is.
        let mut c = Completion::default();
        c.set_text("/xafk", 1);
        assert!(!c.is_open());
        c.set_text("/afk", 1);
        assert_eq!(names(&c), ["afk"]);
    }

    #[test]
    fn a_letter_typed_twice_needs_two_of_them_in_the_name() {
        assert_eq!(names(&typed("/q")), ["quit"]);
        assert!(!typed("/qq").is_open(), "no command has two q");
    }

    #[test]
    fn suggestions_put_word_starts_and_unbroken_runs_before_scattered_letters() {
        // The start of the name, then the start of a word inside it, then the letters apart (the closer the better).
        assert_eq!(
            names(&typed("/co")),
            ["copy", "compact", "auto-compact", "clone", "changelog"]
        );
        // `op` unbroken, the earlier the better; then `o` and `p` apart, `p` at the start of a word first.
        assert_eq!(
            names(&typed("/op")),
            ["copy", "loop", "import-providers", "compact", "auto-compact"]
        );
        // `e` at the start of the name first, then `et` unbroken, then the letters apart.
        assert_eq!(
            names(&typed("/et")),
            ["edit", "export", "settings", "restart", "revert"]
        );
        // The run `ert` first, then `rt` after an `e` that starts the name, then after an `e` inside it.
        assert_eq!(names(&typed("/ert")), ["revert", "export", "restart"]);
        // A gap of two letters after the start of the name beats one of three.
        assert_eq!(names(&typed("/tin")), ["thinking", "settings"]);
    }

    #[test]
    fn a_token_after_whitespace_lists_only_the_inline_commands() {
        let mut c = Completion::default();
        c.set_text("use /", 5);
        assert!(c.is_open());
        assert_eq!(names(&c), vec!["afk", "plan", "loop"]);
        c.set_text("use /zz", 7);
        assert!(!c.is_open(), "no inline command matches: the list closes");
    }

    #[test]
    fn up_moves_the_highlight_back_by_one() {
        let mut c = Completion::default();
        c.set_text("/", 1);
        let second = names(&c)[1];
        for code in [KeyCode::Down, KeyCode::Down, KeyCode::Up, KeyCode::Enter] {
            c.handle_key(key(code));
        }
        assert_eq!(
            c.take_accept(),
            Some(Accept::Submit {
                name: second,
                token: 0..1
            })
        );
    }

    #[test]
    fn a_mid_line_token_is_completed_in_place() {
        let mut c = Completion::default();
        c.set_text("use /lo until", 7);
        assert_eq!(names(&c), vec!["loop"]);
        c.handle_key(key(KeyCode::Tab));
        assert_eq!(
            c.take_accept(),
            Some(Accept::Fill {
                name: "loop",
                token: 4..7
            })
        );
        // Enter takes a name typed whole; half a name mid-line is the sentence's, and Enter is the editor's.
        c.set_text("use /lo until", 7);
        assert_eq!(c.handle_key(key(KeyCode::Enter)), Handled::Ignored);
        c.set_text("use /loop until", 9);
        c.handle_key(key(KeyCode::Enter));
        assert_eq!(
            c.take_accept(),
            Some(Accept::Submit {
                name: "loop",
                token: 4..9
            })
        );
    }

    #[test]
    fn the_list_follows_the_cursor_and_closes_outside_the_token() {
        let mut c = Completion::default();
        c.set_text("/lo", 3);
        assert!(c.is_open());
        c.set_text("/lo", 0);
        assert!(!c.is_open(), "the cursor before the slash is no token");
    }
}

#[cfg(test)]
mod hostile {
    use proptest::prelude::*;
    use spidair_testkit::hostile::{boundary, cases, hostile_text};

    use super::*;

    proptest! {
        #![proptest_config(cases())]

        /// Any text, any cursor on a character boundary: the token is a slash and a name inside the text, and the typed
        /// name is what follows the slash. Never a panic, whatever stands before the name.
        #[test]
        fn name_token_stays_on_the_text(text in hostile_text(), pick in any::<usize>()) {
            let cursor = boundary(&text, pick);
            if let Some((token, typed)) = name_token(&text, cursor) {
                prop_assert!(text.is_char_boundary(token.start) && text.is_char_boundary(token.end));
                prop_assert!(token.end <= text.len() && token.start < token.end);
                prop_assert!(slice_or_empty(&text, token.start..).starts_with('/'));
                prop_assert_eq!(typed, slice_or_empty(&text, token.start + 1..token.end));
            }
        }

        /// The list for any text and cursor: no panic, and the filter never offers more commands than the table has.
        #[test]
        fn completion_set_text_and_filter_do_not_panic(text in hostile_text(), pick in any::<usize>(), query in hostile_text()) {
            let mut completion = Completion::default();
            completion.set_text(&text, boundary(&text, pick));
            let _ = completion.is_open();
            prop_assert!(filter(&query, true).len() <= TABLE.len());
            prop_assert!(filter(&query, false).len() <= TABLE.len());
        }
    }
}
