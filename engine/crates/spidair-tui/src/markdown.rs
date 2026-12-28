//! Markdown to ratatui lines, in Pi's look: headings, wrapped paragraphs, emphasis, inline and fenced code, quotes
//! (and GitHub callouts), nested and task lists, links with their url, rules and GFM tables.
//!
//! Rendering never fails: pulldown-cmark closes whatever a half streamed text leaves open, and a fence that is not
//! closed yet shows without its closing border (a partial closing fence is dropped).

use std::collections::VecDeque;
use std::time::Duration;

use pulldown_cmark::{Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::highlight;
use crate::panel::diagram;
use crate::panel::viewer::{self, DiagramId};
use crate::text::hard_wrap;
use crate::text::slice_or_empty;
use crate::theme::{Theme, Token};

/// Code block lines are indented this much (Pi's `codeBlockIndent`).
const CODE_INDENT: &str = "  ";
/// Rules are at most this wide.
const MAX_RULE: usize = 80;

/// Renders `md` into lines at most `width` columns wide. A mermaid fence is a placeholder when its diagram is at most
/// `width` columns wide (the transcript passes its own cap, see [`render_marked`]).
pub fn render(md: &str, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    render_marked(md, width, width, false, theme).0
}

/// [`render`] with the diagram cap given: a mermaid fence stays a code block when its diagram is wider than
/// `diagram_cap` columns. Also returns the rows that are diagram placeholders, with the diagram each one opens.
/// With `drawing`, a mermaid fence that the text ends inside (it is still streamed) is the drawing placeholder line,
/// not its source.
pub(crate) fn render_marked(
    md: &str,
    width: u16,
    diagram_cap: u16,
    drawing: bool,
    theme: &Theme,
) -> (Vec<Line<'static>>, Vec<(usize, DiagramId)>) {
    render_with(md, width, diagram_cap, drawing, theme, false)
}

/// [`render_marked`] for a user's prompt: a newline in the text is a line break, not a space, so each line the operator
/// (or an extension's message) wrote keeps its own row.
pub(crate) fn render_prompt(
    md: &str,
    width: u16,
    diagram_cap: u16,
    theme: &Theme,
) -> (Vec<Line<'static>>, Vec<(usize, DiagramId)>) {
    render_with(md, width, diagram_cap, false, theme, true)
}

fn render_with(
    md: &str,
    width: u16,
    diagram_cap: u16,
    drawing: bool,
    theme: &Theme,
    line_breaks: bool,
) -> (Vec<Line<'static>>, Vec<(usize, DiagramId)>) {
    let mut r = Renderer {
        theme,
        width: usize::from(width.max(1)),
        diagram_cap,
        drawing,
        line_breaks,
        out: Vec::new(),
        diagrams: Vec::new(),
        spans: Vec::new(),
        styles: Vec::new(),
        prefixes: Vec::new(),
        lists: Vec::new(),
        links: Vec::new(),
        code: None,
        table: None,
        blank: false,
    };
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_GFM;
    for (event, range) in Parser::new_ext(md, options).into_offset_iter() {
        // `C:\Users\me\.config`: to Markdown `\.` is a full stop, and the path would lose its backslash.
        let escaped = slice_or_empty(md, ..range.start).ends_with('\\');
        if escaped && matches!(&event, Event::Text(text) if !text.starts_with('\\')) && r.in_windows_path() {
            r.text("\\", r.style());
        }
        r.event(event, slice_or_empty(md, range));
    }
    r.flush();
    (r.out, r.diagrams)
}

/// Word-wraps styled spans to `width` columns. `\n` breaks the line, spaces at a break are dropped and words
/// longer than a line are split by grapheme.
pub(crate) fn wrap(spans: &[Span<'_>], width: usize) -> Vec<Vec<Span<'static>>> {
    let mut w = Wrapper {
        width: width.max(1),
        lines: vec![Vec::new()],
        col: 0,
        word: Vec::new(),
        word_width: 0,
        space: Vec::new(),
        space_width: 0,
    };
    for span in spans {
        for g in span.content.graphemes(true) {
            if g == "\n" || g == "\r\n" {
                w.end_word();
                w.space.clear();
                w.space_width = 0;
                w.new_line();
            } else if g.chars().all(char::is_whitespace) {
                w.end_word();
                push_piece(&mut w.space, g, span.style);
                w.space_width += crate::text::width(g);
            } else {
                push_piece(&mut w.word, g, span.style);
                w.word_width += crate::text::width(g);
            }
        }
    }
    w.end_word();
    w.lines
        .into_iter()
        .map(|pieces| pieces.into_iter().map(|(s, st)| Span::styled(s, st)).collect())
        .collect()
}

/// Bytes of a text that hold finished top-level blocks: the start of the last line that follows a blank line
/// outside a fenced code block and begins a new block (not indented, not a list item, which could still continue a
/// list). Text appended later cannot change how those blocks render, so a streaming view lays them out once.
///
/// A growing text is scanned once: [`Finished::len`] reads each complete line once and only the partial last line
/// again.
#[derive(Default)]
pub(crate) struct Finished {
    /// Byte offset of the first line not scanned yet (always the start of a line).
    at: usize,
    /// The split over the complete lines scanned.
    split: usize,
    /// The last complete line was blank.
    blank: bool,
    /// The fence the scanned text is inside, if any.
    fence: Option<String>,
}

impl Finished {
    /// The split of `md`, which extends the text of the previous call (the whole text in one call).
    pub(crate) fn len(&mut self, md: &str) -> usize {
        while let Some(end) = slice_or_empty(md, self.at..).find('\n') {
            let start = self.at;
            self.at += end + 1;
            self.scan(slice_or_empty(md, start..self.at), start);
        }
        let partial = slice_or_empty(md, self.at..);
        let text = partial.trim();
        let starts_block = !partial.starts_with(char::is_whitespace) && !text.is_empty() && !is_list_item(text);
        if self.fence.is_none() && self.blank && starts_block {
            self.at
        } else {
            self.split
        }
    }

    /// Reads one complete line that starts at `start`.
    fn scan(&mut self, line: &str, start: usize) {
        let text = line.trim();
        if let Some(open) = &self.fence {
            if closes(open, line) {
                self.fence = None;
            }
            return;
        }
        if self.blank && !line.starts_with(char::is_whitespace) && !text.is_empty() && !is_list_item(text) {
            self.split = start;
        }
        // As `open_code_with` reads it: a backtick fence cannot have a backtick after it, so such a line is prose.
        let opens = fence_marker(text)
            .filter(|fence| !(fence.starts_with('`') && slice_or_empty(text, fence.len()..).contains('`')));
        self.fence = opens.map(str::to_owned);
        self.blank = text.is_empty();
    }
}

/// The backticks or tildes opening a fence line (three or more), `None` for other lines.
fn fence_marker(line: &str) -> Option<&str> {
    let c = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let n = line.len() - line.trim_start_matches(c).len();
    (n >= 3).then(|| slice_or_empty(line, ..n))
}

/// A bullet (`-`, `*`, `+`) or ordered (`1.`, `1)`) list item.
fn is_list_item(line: &str) -> bool {
    let digits = line.trim_start_matches(|c: char| c.is_ascii_digit());
    let rest = match line.len() - digits.len() {
        0 => line.strip_prefix(['-', '*', '+']),
        _ => digits.strip_prefix(['.', ')']),
    };
    rest.is_some_and(|r| r.is_empty() || r.starts_with(' '))
}

type Piece = (String, Style);

fn push_piece(pieces: &mut Vec<Piece>, g: &str, style: Style) {
    match pieces.last_mut() {
        Some((s, st)) if *st == style => s.push_str(g),
        _ => pieces.push((g.to_owned(), style)),
    }
}

struct Wrapper {
    width: usize,
    lines: Vec<Vec<Piece>>,
    col: usize,
    word: Vec<Piece>,
    word_width: usize,
    space: Vec<Piece>,
    space_width: usize,
}

impl Wrapper {
    fn new_line(&mut self) {
        self.lines.push(Vec::new());
        self.col = 0;
    }

    fn put(&mut self, pieces: Vec<Piece>, width: usize) {
        if let Some(line) = self.lines.last_mut() {
            for (s, st) in pieces {
                push_piece(line, &s, st);
            }
        }
        self.col += width;
    }

    /// Places the pending word (and the space before it) on the current or a new line.
    fn end_word(&mut self) {
        if self.word.is_empty() {
            return;
        }
        let word = std::mem::take(&mut self.word);
        let word_width = std::mem::take(&mut self.word_width);
        let space = std::mem::take(&mut self.space);
        let space_width = std::mem::take(&mut self.space_width);
        if self.col > 0 && self.col + space_width + word_width > self.width {
            self.new_line();
        } else if self.col > 0 {
            self.put(space, space_width);
        }
        if self.col + word_width <= self.width {
            self.put(word, word_width);
            return;
        }
        for (g, st) in word.iter().flat_map(|(s, st)| s.graphemes(true).map(move |g| (g, *st))) {
            let gw = crate::text::width(g);
            if self.col > 0 && self.col + gw > self.width {
                self.new_line();
            }
            self.put(vec![(g.to_owned(), st)], gw);
        }
    }
}

/// Line prefix of an open quote or list item: `first` on its first line (the list marker), `rest` after.
struct Prefix {
    first: Option<Span<'static>>,
    rest: Span<'static>,
}

struct Code {
    lang: String,
    text: String,
    closed: bool,
}

#[derive(Default)]
struct Table {
    aligns: Vec<Alignment>,
    rows: Vec<Vec<Vec<Span<'static>>>>,
}

struct Renderer<'t> {
    theme: &'t Theme,
    width: usize,
    /// The widest diagram the fit gate accepts, in columns. Set by the caller, not by the column the fence is in, so
    /// the placeholder-or-raw decision does not change with the transcript's width or the viewer.
    diagram_cap: u16,
    /// A mermaid fence the text ends inside is still streamed: it is the drawing placeholder, not its source.
    drawing: bool,
    out: Vec<Line<'static>>,
    /// Rows of the diagram placeholders in `out`.
    diagrams: Vec<(usize, DiagramId)>,
    /// Inline content of the open paragraph, heading or table cell.
    spans: Vec<Span<'static>>,
    /// Inline styles (emphasis, links, heading, quote), innermost last.
    styles: Vec<Style>,
    /// Prefixes of the open quotes and list items, outermost first.
    prefixes: Vec<Prefix>,
    /// Open lists: the next number of an ordered list.
    lists: Vec<Option<u64>>,
    /// Open links: url and the index of their first span.
    links: Vec<(String, usize)>,
    code: Option<Code>,
    table: Option<Table>,
    /// A blank line is due before the next block.
    blank: bool,
    /// A newline in a paragraph is a line break (a prompt), not the space `CommonMark` makes of it.
    line_breaks: bool,
}

impl Renderer<'_> {
    fn event(&mut self, event: Event<'_>, source: &str) {
        match event {
            Event::Start(tag) => self.start(tag, source),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => match &mut self.code {
                Some(code) => code.text.push_str(&t),
                None => self.text(&t, self.style()),
            },
            Event::Code(t) => self.text(&t, self.style().patch(self.theme.fg(Token::MdCode))),
            Event::Html(t) | Event::InlineHtml(t) => self.text(t.trim_end_matches('\n'), self.style()),
            Event::InlineMath(t) | Event::DisplayMath(t) | Event::FootnoteReference(t) => {
                self.text(&t, self.style());
            }
            Event::SoftBreak if self.line_breaks => self.text("\n", self.style()),
            Event::SoftBreak => self.text(" ", self.style()),
            Event::HardBreak => self.text("\n", self.style()),
            Event::Rule => {
                self.block_start();
                let n = self.width.saturating_sub(self.prefix_width()).clamp(1, MAX_RULE);
                self.line(vec![Span::styled("─".repeat(n), self.theme.fg(Token::MdHr))]);
                self.blank = true;
            }
            Event::TaskListMarker(done) => {
                let mark = if done { "☑ " } else { "☐ " };
                self.text(mark, self.theme.fg(Token::MdListBullet));
            }
        }
    }

    fn start(&mut self, tag: Tag<'_>, source: &str) {
        match tag {
            Tag::Paragraph | Tag::HtmlBlock | Tag::DefinitionListTitle | Tag::DefinitionListDefinition => {
                self.block_start();
            }
            Tag::Heading { level, .. } => self.heading(level),
            Tag::BlockQuote(kind) => self.quote(kind),
            Tag::CodeBlock(kind) => {
                self.block_start();
                let (lang, closed) = match kind {
                    CodeBlockKind::Fenced(info) => (lang_of(&info), fence_closed(source)),
                    CodeBlockKind::Indented => (String::new(), true),
                };
                self.code = Some(Code {
                    lang,
                    text: String::new(),
                    closed,
                });
            }
            Tag::List(start) => {
                if self.lists.is_empty() {
                    self.block_start();
                } else {
                    self.flush();
                }
                self.lists.push(start);
            }
            Tag::Item => self.item(),
            Tag::Table(aligns) => {
                self.block_start();
                self.table = Some(Table {
                    aligns,
                    rows: Vec::new(),
                });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.rows.push(Vec::new());
                }
            }
            Tag::Emphasis => self.push_style(Style::new().add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(Style::new().add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self.push_style(Style::new().add_modifier(Modifier::CROSSED_OUT)),
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.push_style(self.theme.fg(Token::MdLink).add_modifier(Modifier::UNDERLINED));
                self.links.push((dest_url.into_string(), self.spans.len()));
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock | TagEnd::DefinitionListTitle | TagEnd::DefinitionListDefinition => {
                self.flush();
                self.blank = true;
            }
            TagEnd::Heading(_) | TagEnd::BlockQuote(_) => {
                self.flush();
                self.styles.pop();
                if matches!(tag, TagEnd::BlockQuote(_)) {
                    self.prefixes.pop();
                }
                self.blank = true;
            }
            TagEnd::CodeBlock => self.code_block(),
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                self.blank |= self.lists.is_empty();
            }
            TagEnd::Item => {
                self.flush();
                if self.prefixes.last().is_some_and(|p| p.first.is_some()) {
                    self.line(Vec::new());
                }
                self.prefixes.pop();
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.spans);
                if let Some(row) = self.table.as_mut().and_then(|t| t.rows.last_mut()) {
                    row.push(cell);
                }
            }
            TagEnd::Table => self.table(),
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link | TagEnd::Image => self.link_end(),
            _ => {}
        }
    }

    fn style(&self) -> Style {
        self.styles.iter().fold(Style::new(), |acc, s| acc.patch(*s))
    }

    fn push_style(&mut self, style: Style) {
        self.styles.push(style);
    }

    /// Pushes inline text. A tab is three columns (as in code), so a row never overflows its width.
    fn text(&mut self, text: &str, style: Style) {
        self.spans.push(Span::styled(text.replace('\t', "   "), style));
    }

    /// Whether the text so far ends in a path from a Windows drive (`C:\Users`).
    fn in_windows_path(&self) -> bool {
        let mut word: Vec<char> = Vec::new();
        for c in self.spans.iter().rev().flat_map(|span| span.content.chars().rev()) {
            if c.is_whitespace() {
                break;
            }
            word.push(c);
        }
        // Backwards: `:C` at the end so far or behind a backslash, with no other letter in front of the drive's.
        let drive = |at: usize| {
            word.get(at + 1).is_some_and(char::is_ascii_alphabetic)
                && word.get(at + 2).is_none_or(|c| !c.is_alphanumeric())
                && at.checked_sub(1).is_none_or(|next| word[next] == '\\')
        };
        self.code.is_none() && word.iter().rposition(|c| *c == ':').is_some_and(drive)
    }

    fn prefix_width(&self) -> usize {
        self.prefixes.iter().map(|p| p.rest.width()).sum()
    }

    /// Emits one line behind the open prefixes (a list marker on the item's first line).
    fn line(&mut self, content: Vec<Span<'static>>) {
        let mut spans: Vec<Span<'static>> = Vec::with_capacity(self.prefixes.len() + content.len());
        for p in &mut self.prefixes {
            spans.push(p.first.take().unwrap_or_else(|| p.rest.clone()));
        }
        spans.extend(content);
        self.out.push(Line::from(spans));
    }

    /// Wraps and emits the pending inline content.
    fn flush(&mut self) {
        if self.spans.is_empty() {
            return;
        }
        let spans = std::mem::take(&mut self.spans);
        let width = self.width.saturating_sub(self.prefix_width());
        for line in wrap(&spans, width) {
            self.line(line);
        }
    }

    /// Starts a block: ends the pending inline content and emits the blank line due before it.
    fn block_start(&mut self) {
        self.flush();
        if std::mem::take(&mut self.blank) && !self.out.is_empty() {
            let spans: Vec<Span<'static>> = self.prefixes.iter().map(|p| p.rest.clone()).collect();
            self.out.push(Line::from(spans));
        }
    }

    fn heading(&mut self, level: HeadingLevel) {
        self.block_start();
        let mut style = self.theme.fg(Token::MdHeading).add_modifier(Modifier::BOLD);
        if level == HeadingLevel::H1 {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        self.push_style(style);
        let depth = level as usize;
        if depth >= 3 {
            self.text(&format!("{} ", "#".repeat(depth)), self.style());
        }
    }

    fn quote(&mut self, kind: Option<BlockQuoteKind>) {
        self.block_start();
        self.prefixes.push(Prefix {
            first: None,
            rest: Span::styled("│ ", self.theme.fg(Token::MdQuoteBorder)),
        });
        self.push_style(self.theme.fg(Token::MdQuote).add_modifier(Modifier::ITALIC));
        if let Some(kind) = kind {
            let (glyph, label) = match kind {
                BlockQuoteKind::Note => ("ℹ", "Note"),
                BlockQuoteKind::Tip => ("◆", "Tip"),
                BlockQuoteKind::Important => ("⚑", "Important"),
                BlockQuoteKind::Warning => ("▲", "Warning"),
                BlockQuoteKind::Caution => ("✕", "Caution"),
            };
            let title = vec![Span::styled(
                format!("{glyph} {label}"),
                self.style().add_modifier(Modifier::BOLD),
            )];
            self.line(title);
        }
    }

    fn item(&mut self) {
        self.flush();
        if std::mem::take(&mut self.blank) {
            let spans: Vec<Span<'static>> = self.prefixes.iter().map(|p| p.rest.clone()).collect();
            self.out.push(Line::from(spans));
        }
        let marker = match self.lists.last_mut() {
            Some(Some(n)) => {
                *n += 1;
                format!("{}. ", *n - 1)
            }
            _ => "- ".to_owned(),
        };
        let rest = Span::raw(" ".repeat(marker.width()));
        self.prefixes.push(Prefix {
            first: Some(Span::styled(marker, self.theme.fg(Token::MdListBullet))),
            rest,
        });
    }

    fn link_end(&mut self) {
        self.styles.pop();
        let Some((url, start)) = self.links.pop() else {
            return;
        };
        let text: String = self.spans[start.min(self.spans.len())..]
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        if !url.is_empty() && text != url && text != url.trim_start_matches("mailto:") {
            self.text(&format!(" ({url})"), self.theme.fg(Token::MdLinkUrl));
        }
    }

    fn code_block(&mut self) {
        let Some(code) = self.code.take() else {
            return;
        };
        if !code.closed && code.lang == "mermaid" && self.drawing {
            // Still streamed: its source is not shown, and the diagram is drawn once the fence closes.
            self.line(vec![Span::styled(
                diagram::DRAWING_PLACEHOLDER,
                self.theme.fg(Token::Muted),
            )]);
            self.blank = true;
            return;
        }
        if code.closed
            && code.lang == "mermaid"
            && let Some((id, d)) = viewer::lookup(&code.text)
            && diagram::fits(&d, self.diagram_cap)
        {
            self.diagrams.push((self.out.len(), id));
            self.line(vec![Span::styled(
                diagram::placeholder(&d),
                self.theme.fg(Token::Muted),
            )]);
            self.blank = true;
            return;
        }
        let border = self.theme.fg(Token::MdCodeBlockBorder);
        let style = self.theme.fg(Token::MdCodeBlock);
        let text = code.text.replace('\t', "   ");
        let mut lines: Vec<&str> = text.strip_suffix('\n').unwrap_or(&text).split('\n').collect();
        if !code.closed && lines.last().is_some_and(|l| is_fence(l.trim())) {
            lines.pop();
        }
        let rows = highlight::highlight(&code.lang, &lines).unwrap_or_else(|| {
            lines
                .iter()
                .map(|l| vec![Span::styled((*l).to_owned(), style)])
                .collect()
        });
        let width = self.width.saturating_sub(self.prefix_width() + CODE_INDENT.len());
        let shades = highlight::Shades::new(self.theme);
        let mut widest = 0;
        for row in rows {
            widest = widest.max(row_string(&row).width());
            for spans in code_row(row, style, shades, width) {
                self.line(spans);
            }
        }
        if code.closed {
            // The bottom border: a rule under the block. The closing fence itself is not shown.
            let n = (CODE_INDENT.len() + widest).clamp(1, self.width.saturating_sub(self.prefix_width()).max(1));
            self.line(vec![Span::styled("─".repeat(n), border)]);
        }
        self.blank = true;
    }

    fn table(&mut self) {
        let Some(table) = self.table.take() else {
            return;
        };
        self.blank = true;
        let cols = table.rows.iter().map(Vec::len).max().unwrap_or(0);
        if cols == 0 {
            return;
        }
        let avail = self.width.saturating_sub(self.prefix_width() + 3 * cols + 1);
        if avail < 3 * cols {
            self.table_as_text(table);
            return;
        }
        let mut widths = vec![1; cols];
        for row in &table.rows {
            for (i, cell) in row.iter().enumerate() {
                widths[i] = widths[i].max(cell.iter().map(Span::width).sum());
            }
        }
        while widths.iter().sum::<usize>() > avail {
            let widest = (0..cols).max_by_key(|&i| widths[i]).unwrap_or(0);
            widths[widest] -= 1;
        }
        let rule = |l: &str, m: &str, r: &str| {
            let bars: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
            vec![Span::raw(format!("{l}─{}─{r}", bars.join(&format!("─{m}─"))))]
        };
        let (top, sep, bottom) = (rule("┌", "┬", "┐"), rule("├", "┼", "┤"), rule("└", "┴", "┘"));
        self.line(top);
        let last = table.rows.len() - 1;
        for (r, row) in table.rows.iter().enumerate() {
            let bold = if r == 0 { Modifier::BOLD } else { Modifier::empty() };
            self.table_row(row, &widths, &table.aligns, bold);
            if r < last {
                self.line(sep.clone());
            }
        }
        self.line(bottom);
    }

    fn table_row(&mut self, row: &[Vec<Span<'static>>], widths: &[usize], aligns: &[Alignment], bold: Modifier) {
        let cells: Vec<Vec<Vec<Span<'static>>>> = widths
            .iter()
            .enumerate()
            .map(|(i, w)| row.get(i).map_or_else(|| vec![Vec::new()], |c| wrap(c, *w)))
            .collect();
        let height = cells.iter().map(Vec::len).max().unwrap_or(1);
        for n in 0..height {
            self.line(row_line(&cells, n, widths, aligns, bold));
        }
    }

    /// A table too wide for the screen: one wrapped line per row, cells separated by `|`.
    fn table_as_text(&mut self, table: Table) {
        let sep = Span::styled(" | ", self.theme.fg(Token::Muted));
        for (r, row) in table.rows.into_iter().enumerate() {
            let bold = if r == 0 { Modifier::BOLD } else { Modifier::empty() };
            let cells: Vec<Vec<Span<'static>>> = row.into_iter().map(|c| bolden(c, bold)).collect();
            self.spans = cells.join(&sep);
            self.flush();
        }
    }
}

/// `lines` behind one column of padding, `base` under their own styles.
pub(crate) fn pad(lines: Vec<Line<'static>>, base: Style) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|line| {
            let spans = std::iter::once(Span::raw(" "))
                .chain(line.spans.into_iter().map(|s| {
                    let style = base.patch(s.style);
                    s.style(style)
                }))
                .collect::<Vec<_>>();
            Line::from(spans)
        })
        .collect()
}

/// Line `n` of a table row whose cells are wrapped to `widths`.
fn row_line(
    cells: &[Vec<Vec<Span<'static>>>],
    n: usize,
    widths: &[usize],
    aligns: &[Alignment],
    bold: Modifier,
) -> Vec<Span<'static>> {
    let mut spans = vec![Span::raw("│ ")];
    for (i, cell) in cells.iter().enumerate() {
        let content = bolden(cell.get(n).cloned().unwrap_or_default(), bold);
        let pad = widths[i].saturating_sub(content.iter().map(Span::width).sum());
        let left = match aligns.get(i) {
            Some(Alignment::Right) => pad,
            Some(Alignment::Center) => pad / 2,
            _ => 0,
        };
        spans.push(Span::raw(" ".repeat(left)));
        spans.extend(content);
        spans.push(Span::raw(" ".repeat(pad - left)));
        spans.push(Span::raw(if i + 1 < cells.len() { " │ " } else { " │" }));
    }
    spans
}

/// Cuts `spans` into the consecutive `pieces` of their text (pieces are whole graphemes, so each cut is a char
/// boundary). Keeps the colours of the spans.
fn split_spans(spans: Vec<Span<'static>>, pieces: &[String]) -> Vec<Vec<Span<'static>>> {
    let mut queue: VecDeque<Span<'static>> = spans.into();
    pieces
        .iter()
        .map(|piece| {
            let mut need = piece.len();
            let mut line = Vec::new();
            while need > 0 {
                let Some(span) = queue.pop_front() else { break };
                if span.content.len() <= need {
                    need -= span.content.len();
                    line.push(span);
                } else {
                    let style = span.style;
                    let (head, tail) = span.content.split_at(need);
                    line.push(Span::styled(head.to_owned(), style));
                    queue.push_front(Span::styled(tail.to_owned(), style));
                    need = 0;
                }
            }
            line
        })
        .collect()
}

fn bolden(spans: Vec<Span<'static>>, bold: Modifier) -> Vec<Span<'static>> {
    spans
        .into_iter()
        .map(|s| {
            let style = s.style.add_modifier(bold);
            s.style(style)
        })
        .collect()
}

/// The text of a highlighted code row.
fn row_string(row: &[Span<'_>]) -> String {
    row.iter().map(|s| s.content.as_ref()).collect()
}

/// A highlighted code row cut to `width` columns; each piece starts with [`CODE_INDENT`]. Spans without a colour of
/// their own take `style`.
fn code_row(row: Vec<Span<'static>>, style: Style, shades: highlight::Shades, width: usize) -> Vec<Vec<Span<'static>>> {
    let row: Vec<Span<'static>> = row
        .into_iter()
        .map(|s| {
            let mut own = s.style;
            own.fg = own.fg.map(|colour| shades.of(colour));
            let st = style.patch(own);
            s.style(st)
        })
        .collect();
    let text = row_string(&row);
    split_spans(row, &hard_wrap(&text, width))
        .into_iter()
        .map(|piece| {
            let mut spans = vec![Span::raw(CODE_INDENT)];
            spans.extend(piece);
            spans
        })
        .collect()
}

/// A fenced code block that is still open at the end of a streamed text. Its highlighting follows the text as it grows
/// ([`highlight::Live`]), and a frame lays out only the lines whose colours changed. The rows are the ones [`render`]
/// gives for the same text, except after a fallback to plain rows (see [`highlight::FRAME_BUDGET`]).
pub(crate) struct OpenCode {
    /// The fence the block opened with: a line of it (or a longer run of the same character) closes the block.
    fence: String,
    /// The highlighting of the body (the text after the fence line).
    live: highlight::Live,
    /// Byte offset in the text where the body starts.
    body: usize,
    /// Byte offset of the first line not yet checked for the closing fence.
    scanned: usize,
    /// Length of the layout before the block's rows; the rows are laid out after it.
    committed: usize,
    /// For each body line laid out, how many rows (from `committed`) come before it.
    starts: Vec<usize>,
    /// How many rows (from `committed`) are laid out.
    rows: usize,
}

/// The open fenced code block that `md` (trimmed) starts with. `None` when `md` does not start with a fence line
/// that is complete, when the fence line is one this cannot lay out the way [`render`] does, or when the block is a
/// mermaid fence (while it streams it is the drawing placeholder, see [`render_marked`]).
pub(crate) fn open_code(md: &str) -> Option<OpenCode> {
    // Unit tests compare the streamed rows with a whole render, so they do not depend on how fast the machine is.
    let budget = if cfg!(test) {
        None
    } else {
        Some(highlight::FRAME_BUDGET)
    };
    open_code_with(md, budget)
}

/// [`open_code`] with the frame budget given: `None` never falls back.
pub(crate) fn open_code_with(md: &str, budget: Option<Duration>) -> Option<OpenCode> {
    let end = md.find('\n')?;
    let line = slice_or_empty(md, ..end);
    let fence = fence_marker(line)?;
    let info = slice_or_empty(line, fence.len()..);
    // pulldown-cmark unescapes info strings, and a backtick fence cannot have backticks in its info string.
    if info.contains(['\\', '&', '\r']) || (fence.starts_with('`') && info.contains('`')) {
        return None;
    }
    let lang = lang_of(info);
    if lang == "mermaid" {
        return None;
    }
    let highlighting = highlight::Live::new(&lang, budget).unwrap_or_else(highlight::Live::plain);
    Some(OpenCode {
        fence: fence.to_owned(),
        live: highlighting,
        body: end + 1,
        scanned: end + 1,
        committed: 0,
        starts: Vec::new(),
        rows: 0,
    })
}

impl OpenCode {
    /// Lays `md` (this block, possibly grown since the last call) out into `lines` as [`render`] would, padded
    /// behind `base`. The opening fence line is not shown, as in [`render`]. Later calls keep the rows of the lines
    /// their text did not change and add the rows of the lines after them. Returns `false` when the text is no
    /// longer an open block it can lay out (it closed, or has a carriage return): `lines` is then to be cut back and
    /// the text rendered whole.
    pub(crate) fn lay_out(
        &mut self,
        md: &str,
        width: u16,
        theme: &Theme,
        base: Style,
        lines: &mut Vec<Line<'static>>,
    ) -> bool {
        let style = theme.fg(Token::MdCodeBlock);
        let shades = highlight::Shades::new(theme);
        let code_width = usize::from(width.max(1)).saturating_sub(CODE_INDENT.len());
        if self.committed == 0 {
            // The first call: what is in `lines` before the block stays.
            self.committed = lines.len();
        }
        let mut at = self.scanned;
        while let Some(end) = slice_or_empty(md, at..).find('\n') {
            let line = slice_or_empty(md, at..at + end);
            if closes(&self.fence, line) || line.contains('\r') {
                return false;
            }
            at += end + 1;
        }
        self.scanned = at;
        let partial = slice_or_empty(md, at..);
        if closes(&self.fence, partial) || partial.contains('\r') {
            return false;
        }
        let changed = self.live.set(&slice_or_empty(md, self.body..).replace('\t', "   "));
        let keep = self.starts.get(changed).copied().unwrap_or(self.rows);
        self.starts.truncate(changed);
        self.rows = keep;
        lines.truncate(self.committed + keep);
        let rows = self.live.rows();
        // The last line is not shown while it looks like a fence (it may be the closing one), as in [`render`].
        let hidden_last = is_fence(partial.trim());
        for (i, row) in rows.iter().enumerate().skip(changed) {
            self.starts.push(self.rows);
            if hidden_last && i + 1 == rows.len() {
                continue;
            }
            let laid = code_row(row.clone(), style, shades, code_width);
            self.rows += laid.len();
            lines.extend(pad(laid.into_iter().map(Line::from).collect(), base));
        }
        true
    }
}

/// True when `line` closes a fence opened with `open`: only fence characters, at least as many as opened it.
fn closes(open: &str, line: &str) -> bool {
    let text = line.trim();
    fence_marker(text).is_some_and(|m| m.starts_with(open) && m == text)
}

fn lang_of(info: &str) -> String {
    info.split_whitespace().next().unwrap_or_default().to_owned()
}

/// A run of three or more backticks or tildes (a fence line, or a partial one while streaming).
fn is_fence(line: &str) -> bool {
    !line.is_empty() && (line.chars().all(|c| c == '`') || line.chars().all(|c| c == '~'))
}

/// Whether the fenced block `source` ends with its closing fence.
fn fence_closed(source: &str) -> bool {
    let fence: String = source
        .trim_start()
        .chars()
        .take_while(|c| *c == '`' || *c == '~')
        .collect();
    let mut lines = source.trim_end().lines();
    lines.next();
    lines
        .next_back()
        .is_some_and(|last| last.trim().starts_with(&fence) && is_fence(last.trim()))
}

#[cfg(test)]
mod hostile {
    use proptest::prelude::*;
    use spidair_testkit::hostile::{cases, hostile_text};

    use super::*;

    proptest! {
        #![proptest_config(cases())]

        /// Markdown's word wrap of styled spans: every wrapped line fits the width, except one grapheme that is wider
        /// than the width by itself.
        #[test]
        fn wrap_breaks_within_the_width(text in hostile_text(), width in 0usize..60) {
            let spans = [Span::raw(text)];
            for line in wrap(&spans, width) {
                let cells: usize = line.iter().map(|s| crate::text::width(&s.content)).sum();
                let wide = line
                    .iter()
                    .flat_map(|s| s.content.graphemes(true))
                    .filter(|g| crate::text::width(g) > 0)
                    .count();
                prop_assert!(cells <= width.max(1) || wide <= 1, "{line:?} wider than {width}");
            }
        }
    }
}
