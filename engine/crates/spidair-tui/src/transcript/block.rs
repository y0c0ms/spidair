//! One entry of the transcript and its layout at a width.

use std::time::Instant;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use spidair_anim::StreamReveal;
use spidair_types::{ContentBlock, ImageContent};

use super::brief::Brief;
use super::thinking::{ThinkingStyle, in_theme, run_elapsed_ms, thinking_line};
use super::tool::Tool;
use super::view::{notice_mark, prompt_markdown};
use crate::markdown::{self, Finished, OpenCode, pad};
use crate::panel::viewer::DiagramId;
use crate::prompt_frame::icons::IconMode;
use crate::text::slice_or_empty;
use crate::text::{self, wrap};
use crate::theme::{Theme, Token};

/// What a block shows.
pub(super) enum Kind {
    /// A user prompt (markdown, image labels appended).
    User(String, Option<Brief>),
    /// Assistant text, revealed as it streams.
    Text(Reveal),
    /// Assistant reasoning, revealed as it streams.
    Thinking(Reveal),
    /// A tool call, a background job result or a `!command` run.
    Tool(Box<Tool>),
    /// A one-line note: job started, error, compaction, custom message.
    Label(String, Token),
    /// A notice of several sentences, wrapped to the width: a headline in the token's colour, then dim lines.
    Notice(Vec<String>, Token),
}

/// Streamed text and how many graphemes the block shows, with the times its run started and ended (thinking).
#[derive(Default)]
pub(super) struct Reveal {
    pub(super) stream: StreamReveal,
    pub(super) shown: usize,
    pub(super) started: Option<Instant>,
    pub(super) ended: Option<Instant>,
}

impl Reveal {
    /// A reveal that starts now and has no text yet.
    pub(super) fn begun(now: Instant) -> Self {
        Self {
            started: Some(now),
            ..Self::default()
        }
    }

    /// A reveal that shows `text` at once; its run is over.
    pub(super) fn done(text: &str, now: Instant) -> Self {
        let mut stream = StreamReveal::new();
        stream.push(text, now);
        stream.flush();
        let shown = stream.visible_len(now);
        Self {
            stream,
            shown,
            started: Some(now),
            ended: Some(now),
        }
    }
}

/// Everything a layout depends on besides the block.
pub(super) struct Ctx<'a> {
    pub(super) theme: &'a Theme,
    pub(super) width: u16,
    /// The widest diagram the fit gate accepts (see [`crate::panel::viewer::diagram_cap`]).
    pub(super) diagram_cap: u16,
    pub(super) now: Instant,
    pub(super) show_thinking: bool,
    /// Label of hidden thinking blocks: `None` is the built-in thinking line, `Some("")` hides them.
    pub(super) thinking_label: Option<&'a str>,
    pub(super) thinking_style: ThinkingStyle,
    pub(super) tools_expanded: bool,
    /// The rows an expanded result stops at; every row where find widens the block, as a match may be on any of them.
    pub(super) cap: usize,
    /// One esc press has armed the stop of the run: the running calls say so (see `view::STOP_AGAIN_HINT`).
    pub(super) stop_armed: bool,
}

/// A transcript entry with its lines cached for one width.
pub(super) struct Block {
    pub(super) kind: Kind,
    cache: Option<Cache>,
}

/// The lines of a block at one width.
struct Cache {
    width: u16,
    /// The `tools_expanded` and `cap` it was laid out with.
    expanded: (bool, usize),
    lines: Vec<Line<'static>>,
    /// Rows of diagram placeholders in `lines`, with the diagram each one opens.
    diagrams: Vec<(usize, DiagramId)>,
    /// False once the content changed.
    fresh: bool,
    /// Streamed text: the first `.1` lines show the first `.0` bytes, finished markdown blocks (see
    /// [`markdown::Finished`]), so the next frame lays out only the text after them.
    head: (usize, usize),
    /// Streamed text: the scan of its finished blocks, so a frame reads only the text it gained.
    scan: Finished,
    /// Streamed text: an open fenced code block after the head, whose finished lines stay laid out.
    code: Option<OpenCode>,
}

impl Cache {
    /// Drops the lines and diagram rows after the head.
    fn cut(&mut self) {
        self.lines.truncate(self.head.1);
        self.diagrams.retain(|d| d.0 < self.head.1);
    }

    /// `lines` behind the blank separator line (none when the block is empty); `diagrams` are rows of `lines`.
    fn whole(width: u16, mut lines: Vec<Line<'static>>, mut diagrams: Vec<(usize, DiagramId)>) -> Self {
        if !lines.is_empty() {
            lines.insert(0, spacer());
            for d in &mut diagrams {
                d.0 += 1;
            }
        }
        Self {
            width,
            expanded: (false, 0),
            lines,
            diagrams,
            fresh: true,
            head: (0, 0),
            scan: Finished::default(),
            code: None,
        }
    }
}

impl Block {
    pub(super) fn new(kind: Kind) -> Self {
        Self { kind, cache: None }
    }

    /// The content changed (a streamed text keeps the layout of its finished blocks).
    pub(super) fn invalidate(&mut self) {
        if let Some(c) = &mut self.cache {
            c.fresh = false;
        }
    }

    /// A toggle or the theme changed: lay out from scratch.
    pub(super) fn reset(&mut self) {
        self.cache = None;
    }

    /// The lines at `ctx.width`: a blank separator line, then the content (nothing when the block is empty).
    pub(super) fn lines(&mut self, ctx: &Ctx<'_>) -> &[Line<'static>] {
        // A running call and a hidden thinking run change with the clock: their lines are laid out on every frame.
        let current = self.cache.as_ref().is_some_and(|c| {
            c.width == ctx.width && c.expanded == (ctx.tools_expanded, ctx.cap) && c.fresh && !self.clocked(ctx)
        });
        if !current {
            let old = self
                .cache
                .take()
                .filter(|c| c.width == ctx.width && c.expanded == (ctx.tools_expanded, ctx.cap));
            let mut cache = self.layout(ctx, old);
            cache.expanded = (ctx.tools_expanded, ctx.cap);
            self.cache = Some(cache);
        }
        self.cache.as_ref().map_or(&[], |c| &c.lines)
    }

    fn layout(&mut self, ctx: &Ctx<'_>, old: Option<Cache>) -> Cache {
        let theme = ctx.theme;
        let inner = usize::from(ctx.width.saturating_sub(1).max(1));
        let thinking = theme.fg(Token::ThinkingText).add_modifier(Modifier::ITALIC);
        let mut diagrams = Vec::new();
        let lines = match &mut self.kind {
            Kind::User(text, brief) => {
                let (mut lines, marks) = user(text, ctx.width, ctx.diagram_cap, theme, ctx.thinking_style.icons);
                if let Some(b) = brief {
                    lines.extend(brief_lines(b, ctx, inner));
                }
                diagrams = marks;
                lines
            }
            Kind::Text(r) => return streamed(r, Style::new(), ctx, old),
            Kind::Thinking(r) if ctx.show_thinking => {
                return streamed(r, thinking.add_modifier(Modifier::ITALIC), ctx, old);
            }
            Kind::Thinking(r) => hidden_thinking(r, ctx, inner, thinking),
            Kind::Tool(tool) => tool.layout(ctx),
            // An error is never cut: its reason is often at the end of the provider's message.
            // A warning is read whole too: it says what was done and what it cost.
            Kind::Label(text, token @ (Token::Error | Token::Warning)) => {
                let rows: Vec<String> = text.lines().map(str::to_owned).collect();
                notice(&rows, *token, inner, theme, ctx.thinking_style.icons)
            }
            Kind::Label(text, token) => vec![label(text, *token, inner, theme, ctx.thinking_style.icons)],
            Kind::Notice(lines, token) => notice(lines, *token, inner, theme, ctx.thinking_style.icons),
        };
        Cache::whole(ctx.width, lines, diagrams)
    }

    /// True when the lines show a clock: a running call, or a thinking run that ctrl+t hides while it goes on.
    fn clocked(&self, ctx: &Ctx<'_>) -> bool {
        match &self.kind {
            Kind::Tool(t) => t.is_running(),
            Kind::Thinking(r) => !ctx.show_thinking && r.started.is_some() && r.ended.is_none(),
            _ => false,
        }
    }

    /// The diagram that the placeholder at row `line` of the cached lines opens, if that row is one.
    pub(super) fn diagram_at(&self, line: usize) -> Option<DiagramId> {
        self.cache.as_ref()?.diagrams.iter().find(|d| d.0 == line).map(|d| d.1)
    }

    /// The lines of the last layout (none before the first).
    pub(super) fn laid(&self) -> &[Line<'static>] {
        self.cache.as_ref().map_or(&[], |c| &c.lines)
    }

    /// Rows of the cached lines (0 before the first layout).
    pub(super) fn rows(&self) -> usize {
        self.cache.as_ref().map_or(0, |c| c.lines.len())
    }

    /// The text the find bar searches this block in: the content as it reads, the whole output of a call whether it is
    /// drawn collapsed or not, and the row a call's header shows.
    pub(super) fn search_text(&self, out: &mut String, icons: IconMode) {
        match &self.kind {
            Kind::User(text, _) | Kind::Label(text, _) => out.push_str(text),
            Kind::Notice(lines, _) => out.push_str(&lines.join("\n")),
            Kind::Text(r) | Kind::Thinking(r) => out.push_str(r.stream.text()),
            Kind::Tool(tool) => tool.search_text(out, icons),
        }
    }
}

/// The shown prefix of a stream at `now`. Once everything received is shown it is the whole text: asking
/// [`StreamReveal::visible`] then would walk from a stale cursor on every frame, so this does not ask.
fn shown(stream: &mut StreamReveal, now: Instant) -> &str {
    stream.visible_len(now);
    if stream.is_caught_up() {
        stream.text()
    } else {
        stream.visible(now)
    }
}

/// Lays out streamed markdown (behind one column of padding, `base` under its styles), reusing the finished blocks
/// `old` laid out already. Once everything received is shown it lays out the whole text, so the final look never
/// depends on how the text arrived.
fn streamed(r: &mut Reveal, base: Style, ctx: &Ctx<'_>, old: Option<Cache>) -> Cache {
    let len = shown(&mut r.stream, ctx.now).len();
    let text = slice_or_empty(r.stream.text(), ..len).trim_start();
    // A mermaid fence the text ends inside is the drawing placeholder, until the message has ended and everything
    // received is shown: then the text is laid out whole, and a fence that never closed shows its source.
    let drawing = !(r.ended.is_some() && r.stream.is_caught_up());
    let mut c = old.unwrap_or_else(|| Cache::whole(ctx.width, Vec::new(), Vec::new()));
    let split = c.scan.len(text);
    if c.head.0 > split {
        // The split moved back (a partial line stopped looking like a block start): lay out from scratch.
        let scan = std::mem::take(&mut c.scan);
        c = Cache::whole(ctx.width, Vec::new(), Vec::new());
        c.scan = scan;
    }
    let width = ctx.width.saturating_sub(2).max(1);
    if split > c.head.0 {
        c.cut();
        c.code = None;
        push_markdown(
            &mut c.lines,
            &mut c.diagrams,
            slice_or_empty(text, c.head.0..split),
            (width, ctx.diagram_cap, drawing),
            ctx.theme,
            base,
        );
        c.head = (split, c.lines.len());
    }
    let tail = slice_or_empty(text, split..).trim();
    c.code = if let Some(mut code) = c.code.take() {
        // The same open block grew: its finished lines stay as they are.
        code.lay_out(tail, width, ctx.theme, base, &mut c.lines).then_some(code)
    } else {
        c.cut();
        markdown::open_code(tail).and_then(|mut code| {
            c.lines.push(separator(&c.lines));
            code.lay_out(tail, width, ctx.theme, base, &mut c.lines).then_some(code)
        })
    };
    if c.code.is_none() {
        // Not (or no longer) an open block: the text is laid out whole behind the head.
        c.cut();
        push_markdown(
            &mut c.lines,
            &mut c.diagrams,
            tail,
            (width, ctx.diagram_cap, drawing),
            ctx.theme,
            base,
        );
    }
    c.fresh = true;
    c
}

/// Appends markdown `md` rendered at `width` behind one column of padding, after the block's separator line (or,
/// after earlier parts, the blank line a whole render puts between two blocks). Diagram placeholders in it are
/// recorded in `diagrams` with their rows in `lines`. `layout` is the width, the diagram cap and `drawing` (as in
/// [`markdown::render_marked`]).
fn push_markdown(
    lines: &mut Vec<Line<'static>>,
    diagrams: &mut Vec<(usize, DiagramId)>,
    md: &str,
    (width, diagram_cap, drawing): (u16, u16, bool),
    theme: &Theme,
    base: Style,
) {
    let md = md.trim();
    if md.is_empty() {
        return;
    }
    lines.push(separator(lines));
    let (body, marks) = markdown::render_marked(md, width, diagram_cap, drawing, theme);
    diagrams.extend(marks.into_iter().map(|(row, id)| (lines.len() + row, id)));
    lines.extend(pad(body, base));
}

/// The line before a block's content: the spacer after an earlier block, or the blank line between two parts of a
/// streamed text.
fn separator(lines: &[Line<'static>]) -> Line<'static> {
    if lines.is_empty() { spacer() } else { Line::from(" ") }
}

/// The blank line between two blocks: it resets the background, so no band shows between them.
fn spacer() -> Line<'static> {
    Line::default().style(Style::reset())
}

/// The user's prompt: markdown on `userMessageBg` behind the prompt glyph (the first line, the rest indented), one row
/// and column of padding. Also the diagram rows.
fn user(
    text: &str,
    width: u16,
    diagram_cap: u16,
    theme: &Theme,
    icons: IconMode,
) -> (Vec<Line<'static>>, Vec<(usize, DiagramId)>) {
    let bg = theme.bg(Token::UserMessageBg);
    let md = prompt_markdown(text.trim(), icons);
    let (body, marks) = markdown::render_prompt(&md, width.saturating_sub(2).max(1), diagram_cap, theme);
    let mut lines = vec![Line::default()];
    lines.extend(pad(body, theme.fg(Token::UserMessageText)));
    lines.push(Line::default());
    let lines = lines.into_iter().map(|l| l.style(bg)).collect();
    // The leading blank line is row 0.
    (lines, marks.into_iter().map(|(row, id)| (row + 1, id)).collect())
}

/// The brief under a user box, outside its background: a dim chip, and with tools expanded the block.
fn brief_lines(b: &Brief, ctx: &Ctx<'_>, width: usize) -> Vec<Line<'static>> {
    let dim = ctx.theme.fg(Token::Muted);
    let mut lines = vec![label(
        &b.chip(),
        Token::Muted,
        width,
        ctx.theme,
        ctx.thinking_style.icons,
    )];
    if ctx.tools_expanded {
        for l in b.body.lines() {
            lines.extend(wrap(&Line::styled(format!(" {l}"), dim), width));
        }
    }
    lines
}

/// A hidden thinking block. Its label: the built-in thinking line (`None`), an extension's label word-wrapped to
/// `width` columns (a label may be longer than the view, and its text must not be cut at the edge), or nothing.
fn hidden_thinking(r: &mut Reveal, ctx: &Ctx<'_>, width: usize, style: Style) -> Vec<Line<'static>> {
    if r.stream.text().trim().is_empty() {
        return Vec::new();
    }
    match ctx.thinking_label {
        Some("") => Vec::new(),
        Some(label) => {
            let mut lines = wrap(&Line::styled(label.to_owned(), style), width);
            for line in &mut lines {
                line.spans.insert(0, Span::raw(" "));
            }
            lines
        }
        None => {
            let active = r.ended.is_none();
            let elapsed = run_elapsed_ms(r.started, r.ended, ctx.now);
            let now_ms = r.started.map_or(0, |s| {
                u64::try_from(ctx.now.saturating_duration_since(s).as_millis()).unwrap_or(0)
            });
            let line = thinking_line(
                r.stream.text(),
                active,
                now_ms,
                elapsed,
                "ctrl+t",
                ctx.thinking_style,
                width,
            );
            pad(vec![in_theme(line, ctx.theme)], Style::new())
        }
    }
}

/// One notice: its level mark and text, in the level's colour, cut to `width` columns (a longer text is cut with `…`).
fn label(text: &str, token: Token, width: usize, theme: &Theme, icons: IconMode) -> Line<'static> {
    let first = text.lines().next().unwrap_or_default();
    let more = if text.lines().nth(1).is_some() { "…" } else { "" };
    let shown = Line::from(Span::styled(
        format!("{} {first}{more}", notice_mark(token, icons)),
        theme.fg(token),
    ));
    let mut line = text::truncate(&shown, width.saturating_sub(1), "…");
    line.spans.insert(0, Span::raw(" "));
    line
}

/// A notice: its mark and headline in the token's colour, the other lines dim, all wrapped and lined up after the mark.
fn notice(lines: &[String], token: Token, width: usize, theme: &Theme, icons: IconMode) -> Vec<Line<'static>> {
    let mark = notice_mark(token, icons);
    let indent = text::width(mark) + 2;
    let room = width.saturating_sub(indent + 1).max(1);
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let style = theme.fg(if i == 0 { token } else { Token::Dim });
        for (j, mut row) in wrap(&Line::styled(line.clone(), style), room).into_iter().enumerate() {
            let lead = if i == 0 && j == 0 {
                Span::styled(format!(" {mark} "), style)
            } else {
                Span::raw(" ".repeat(indent))
            };
            row.spans.insert(0, lead);
            out.push(row);
        }
    }
    out
}

/// `[image: image/png, 34 KB]`.
pub(crate) fn image_label(image: &ImageContent) -> String {
    let bytes = image.data.trim_end_matches('=').len() * 3 / 4;
    format!("[image: {}, {}]", image.mime_type, size_text(bytes))
}

/// A size as text: `512 B`, `2 KB`, `1.4 MB`.
pub(crate) fn size_text(bytes: usize) -> String {
    match bytes {
        n if n < 1024 => format!("{n} B"),
        n if n < 1024 * 1024 => format!("{} KB", n.div_ceil(1024)),
        n => format!(
            "{:.1} MB",
            f64::from(u32::try_from(n / 1024).unwrap_or(u32::MAX)) / 1024.0
        ),
    }
}

/// The text of `blocks` with images as labels, joined by newlines.
pub(super) fn content_text(blocks: &[ContentBlock]) -> String {
    let parts: Vec<String> = blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text(t) => Some(t.text.clone()),
            ContentBlock::Image(i) => Some(image_label(i)),
            _ => None,
        })
        .collect();
    parts.join("\n")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Color;

    use super::*;
    use crate::prompt_frame::icons::IconMode;

    /// The diagram cap of the layout tests.
    const DIAGRAM_CAP: u16 = 60;

    const DOC: &str = "# Title\n\nIntro with **bold** and `code`.\n\n- one\n- two\n\n  nested paragraph\n\n- three\n\n\
                       1. first\n\n2. second\n\n> quoted\n> more\n\n```rust\nfn main() {\n\n    x();\n}\n```\n\n\
                       | a | b |\n|---|---|\n| 1 | 2 |\n\n---\n\nSetext\n===\n\n~~~~\nfence ~~~\n\n~~~~\n\nLast \
                       paragraph that wraps over the edge of a narrow view several times over.\n";

    fn ctx(theme: &Theme, now: Instant) -> Ctx<'_> {
        Ctx {
            theme,
            width: 30,
            diagram_cap: DIAGRAM_CAP,
            now,
            show_thinking: true,
            thinking_label: None,
            thinking_style: ThinkingStyle {
                icons: IconMode::Unicode,
                low_motion: false,
            },
            tools_expanded: false,
            cap: crate::transcript::view::WORK_EXPANDED_LINES,
            stop_armed: false,
        }
    }

    #[test]
    fn streamed_layout_matches_a_whole_layout_at_every_step() {
        let theme = Theme::default();
        let t0 = Instant::now();
        let mut block = Block::new(Kind::Text(Reveal::default()));
        let (mut reused, mut seen) = (0, 0);
        for (i, c) in DOC.as_bytes().chunks(7).enumerate() {
            let now = t0 + Duration::from_millis(40 * u64::try_from(i).unwrap());
            let Kind::Text(r) = &mut block.kind else { unreachable!() };
            r.stream.push(std::str::from_utf8(c).unwrap(), now);
            block.invalidate();
            let got = block.lines(&ctx(&theme, now)).to_vec();
            reused += usize::from(block.cache.as_ref().unwrap().head.0 > 0);
            let Kind::Text(r) = &mut block.kind else { unreachable!() };
            let visible = r.stream.visible(now).to_owned();
            seen = visible.len();
            assert_eq!(got, whole_text(&visible, &theme), "after {visible:?}");
        }
        assert!(reused > 10, "finished blocks were reused {reused} times");
        assert!(seen > DOC.len() * 3 / 4, "the last step showed {seen} bytes");
    }

    /// Streams `doc` in `chunk`-byte deltas, a frame every `gap_ms`, and checks every frame against a whole layout of
    /// what is shown; returns how many frames kept an open code block laid out.
    fn streamed_matches_whole(doc: &str, chunk: usize, gap_ms: u64) -> usize {
        let theme = Theme::default();
        let t0 = Instant::now();
        let mut block = Block::new(Kind::Text(Reveal::default()));
        let mut open_frames = 0;
        for (i, c) in doc.as_bytes().chunks(chunk).enumerate() {
            let now = t0 + Duration::from_millis(gap_ms * u64::try_from(i).unwrap());
            let Kind::Text(r) = &mut block.kind else { unreachable!() };
            r.stream.push(std::str::from_utf8(c).unwrap(), now);
            block.invalidate();
            let got = block.lines(&ctx(&theme, now)).to_vec();
            open_frames += usize::from(block.cache.as_ref().unwrap().code.is_some());
            let Kind::Text(r) = &mut block.kind else { unreachable!() };
            let visible = r.stream.visible(now).to_owned();
            assert_eq!(got, whole_text(&visible, &theme), "after {visible:?}");
        }
        open_frames
    }

    /// A line that only looks like a fence (a backtick fence has no backtick after it) opens no code block: the split
    /// stays out of the real one below it.
    #[test]
    fn a_line_that_only_looks_like_a_fence_does_not_split_the_code_below_it() {
        let doc = "```npm i``` installs it\n\n```\nline one\n\nline two\n```\n\nafter\n";
        for chunk in [3, 7] {
            streamed_matches_whole(doc, chunk, 10_000);
        }
    }

    #[test]
    fn caught_up_frames_match_a_whole_layout() {
        // Every frame shows everything received: the head and the scan carry over, the layout must still be whole.
        streamed_matches_whole(DOC, 7, 10_000);
    }

    #[test]
    fn open_code_block_matches_a_whole_layout_at_every_step() {
        let doc = "Intro line\n```rust\nfn f() {\n\tlet x = \"a\";   \n\n~~~\n    deep\n```\n\n\
                   ```\nplain body with a very long line that has to wrap over the narrow view\n``\n~~~~\n";
        for chunk in [1, 3] {
            assert!(
                streamed_matches_whole(doc, chunk, 40) > 10,
                "chunk {chunk}: the open block was not kept"
            );
        }
        // Frames far apart: the reveal is caught up at every frame.
        assert!(streamed_matches_whole(doc, 3, 10_000) > 10);
        let unknown = "```nosuchlang\nx = 1\ny = 2\n\n  z";
        assert!(streamed_matches_whole(unknown, 1, 40) > 10);
        let closing = "```sh\necho hi\n```";
        streamed_matches_whole(closing, 1, 40);
    }

    #[test]
    fn over_budget_open_block_shows_plain_rows_like_an_unknown_language() {
        let theme = Theme::default();
        let body = "fn f() {\n    let x = 1;\n}\n";
        let lay = |fence: &str| {
            let md = format!("{fence}\n{body}");
            let mut code = markdown::open_code_with(&md, Some(Duration::ZERO)).expect("open block");
            let mut lines = Vec::new();
            assert!(code.lay_out(&md, 30, &theme, Style::new(), &mut lines));
            lines
        };
        // A frame over its budget shows the block plain: the rows are those of a language with no grammar.
        assert_eq!(lay("```rust"), lay("```nosuchlang"));
        assert!(lay("```rust").len() > 3);
    }

    /// The lines of `text` laid out in one go, as `markdown::render_marked` gives them (the reference of the streamed
    /// layout): a spacer, then the markdown behind one column of padding at the width [`ctx`] gives.
    fn whole_text(text: &str, theme: &Theme) -> Vec<Line<'static>> {
        let md = text.trim();
        if md.is_empty() {
            return Vec::new();
        }
        let mut lines = vec![spacer()];
        lines.extend(pad(
            markdown::render_marked(md, 28, DIAGRAM_CAP, true, theme).0,
            Style::new(),
        ));
        lines
    }

    /// Draws `blocks` one after another the way `Transcript::render` does, over a buffer that still shows a
    /// previous frame's background.
    fn draw(blocks: &mut [Block], theme: &Theme) -> Buffer {
        let area = Rect::new(0, 0, 30, 12);
        let mut buf = Buffer::empty(area);
        buf.set_style(area, Style::new().bg(Color::Rgb(1, 2, 3)));
        let rows = blocks
            .iter_mut()
            .flat_map(|b| b.lines(&ctx(theme, Instant::now())).to_vec());
        for (y, line) in (area.y..area.y + area.height).zip(rows) {
            buf.set_style(Rect::new(area.x, y, area.width, 1), line.style);
            buf.set_line(area.x, y, &line, area.width);
        }
        buf
    }

    #[test]
    fn spacer_rows_between_blocks_carry_no_background() {
        let theme = Theme::default();
        let user_bg = theme.bg(Token::UserMessageBg).bg.expect("user message background");
        assert_ne!(user_bg, Color::Reset);
        let mut blocks = [
            Block::new(Kind::User("hi".into(), None)),
            Block::new(Kind::Label("job started".into(), Token::Muted)),
            Block::new(Kind::User("again".into(), None)),
        ];
        let buf = draw(&mut blocks, &theme);
        // Rows: 0 spacer, 1 user top pad, 2 user text, 3 user bottom pad, 4 spacer, 5 label,
        // 6 spacer, 7 user top pad, 8 user text, 9 user bottom pad.
        for y in [0, 4, 6] {
            assert_eq!(buf[(0, y)].bg, Color::Reset, "spacer row {y} paints a background");
            assert_eq!(buf[(10, y)].bg, Color::Reset, "spacer row {y} paints a background");
        }
        for y in [1, 2, 3, 7, 8, 9] {
            assert_eq!(buf[(0, y)].bg, user_bg, "user message row {y} keeps its background");
        }
        assert_eq!(buf[(2, 2)].bg, user_bg, "user message text keeps its background");
        assert_eq!(buf[(2, 8)].bg, user_bg, "second user message text keeps its background");
    }

    #[test]
    fn a_prompt_line_after_a_list_keeps_its_own_row() {
        // The away report: events as a list, then the reminder count. Markdown would join the count onto the last item
        // unless the prompt keeps its line breaks.
        let theme = Theme::default();
        let text = "Away mode off (away 0 min, since 22:13 UTC).\nAnswered for you:\n- 22:13 the agent asked: blocked\nReminders sent to keep going: 1.";
        let (lines, _) = user(text, 80, DIAGRAM_CAP, &theme, IconMode::Nerd);
        let rows: Vec<String> = lines
            .iter()
            .map(|line| line.spans.iter().map(|span| span.content.as_ref()).collect())
            .collect();
        assert!(
            rows.iter().any(|row| row.trim() == "Reminders sent to keep going: 1."),
            "the count has its own row: {rows:?}"
        );
        assert!(rows.iter().all(|row| !row.contains("blocked Reminders")), "{rows:?}");
    }

    #[test]
    fn finished_len_stops_at_open_fences_and_lists() {
        let finished_len = |md: &str| Finished::default().len(md);
        assert_eq!(finished_len("a\n\nb"), 3);
        assert_eq!(finished_len("a\n\n- b\n\n- c"), 0, "a list may go on");
        assert_eq!(finished_len("```\nx\n\ny\n"), 0, "inside an open fence");
        assert_eq!(finished_len("```\nx\n```\n\ny"), 11);
        assert_eq!(finished_len("a\n\n  indented"), 0);
    }

    #[test]
    fn a_growing_text_scans_to_the_same_split_as_a_whole_text() {
        let text = "Intro\n\n- a\n- b\n\n```rust\nfn x() {\n\n}\n```\n\nLast para\nwith two lines\n\n> q\n";
        let mut scan = Finished::default();
        for end in 0..=text.len() {
            if text.is_char_boundary(end) {
                assert_eq!(
                    scan.len(slice_or_empty(text, ..end)),
                    Finished::default().len(slice_or_empty(text, ..end)),
                    "after {end} bytes"
                );
            }
        }
    }
}
