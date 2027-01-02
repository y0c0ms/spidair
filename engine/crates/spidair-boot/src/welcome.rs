//! The welcome screen, the first frame the boot animation climbs into. A port of `welcomeLayout` and `headerLine` of
//! `extensions/status-line/welcome.ts` and `format.ts`, joined the way `index.ts` joins them: in the nerd tier the spider
//! scene on the left (painted by the caller through the `spider` callback), the header, Usage and the others next to it,
//! and the Resume, Todo and Usage columns below. The unicode and ascii tiers draw no spider: the same sections start at
//! column 0, with no art column.
//!
//! The layout is the static, fully typed one (Node's `typeLayout` at the end of its typing): this renderer has no
//! clock. Colours are the theme tokens of the built-in `spidair-minimal` theme. Below [`WELCOME_MIN_COLS`] the
//! welcome is replaced by the one-line header, as in Node, and the spider gets an empty area.

use std::sync::OnceLock;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::activity::{self, Cell, Graph};
use super::glyph::{Depth, GlyphTier};
use super::welcome_data::{
    Access, Activity, RESUME_SLOTS, UsageSlot, WelcomeData, WelcomeInfo, WelcomeProvider, WelcomeSession, WelcomeUsage,
};
use spidair_theme::{Theme, Token};

/// Below this width the welcome is the one-line header (`WELCOME_MIN_COLS` of welcome.ts).
pub const WELCOME_MIN_COLS: u16 = 56;

/// Width of the spider scene in cells (`SCENE.cols` of `spider.ts`).
const SCENE_COLS: u16 = 34;
/// Height of the spider scene in rows (`SCENE.rows` of `spider.ts`).
const SCENE_ROWS: u16 = 15;
/// The nerd tier's art column: one leading space, then the scene.
const ART_COLS: usize = 1 + SCENE_COLS as usize;
/// From this width the sections stand beside the spider.
const WIDE_COLS: usize = 96;
const DOT: &str = "·";

/// The colour of a run of text.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ink {
    /// A token of the theme.
    Theme(Token),
    /// A cell of the activity graph, by its level (0 to 4).
    Level(u8),
}

/// One styled run of text, bold or not.
#[derive(Clone, Debug, PartialEq)]
struct Seg {
    text: String,
    ink: Ink,
    bold: bool,
}

/// How the colours of the activity graph are drawn: the terminal's depth (`None`: 16 colours or none) and whether the
/// background is light.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paint {
    /// The colours the terminal has.
    pub depth: Option<Depth>,
    /// The theme is a light one.
    pub light: bool,
}

/// The five steps of the graph from the web's blue, on a dark and on a light background.
const STEPS_DARK: [[u8; 3]; 5] = [
    [42, 45, 56],
    [47, 57, 110],
    [68, 84, 172],
    [104, 128, 236],
    [170, 190, 255],
];
const STEPS_LIGHT: [[u8; 3]; 5] = [
    [230, 232, 240],
    [190, 200, 246],
    [134, 150, 234],
    [82, 98, 208],
    [42, 52, 140],
];
/// The same steps in the 256 colours.
const STEPS_DARK_256: [u8; 5] = [237, 60, 62, 69, 153];
const STEPS_LIGHT_256: [u8; 5] = [254, 189, 105, 62, 18];

impl Paint {
    /// The style of a cell of `level`: a colour of its own, or the text's where the cell's sign says the level.
    fn level(self, level: u8) -> Style {
        let at = usize::from(level.min(4));
        match (self.depth, self.light) {
            (Some(Depth::TrueColor), light) => {
                let [r, g, b] = if light { STEPS_LIGHT[at] } else { STEPS_DARK[at] };
                Style::new().fg(Color::Rgb(r, g, b))
            }
            (Some(Depth::Ansi256), light) => Style::new().fg(Color::Indexed(if light {
                STEPS_LIGHT_256[at]
            } else {
                STEPS_DARK_256[at]
            })),
            (None, _) if level == 0 => Style::new().fg(theme().color(Token::Dim)),
            (None, _) => Style::new().fg(theme().color(Token::Accent)),
        }
    }

    /// The sign of a cell. Where a colour cannot say the level (16 colours, no colour, ascii), the sign does.
    fn sign(self, cell: Cell, tier: GlyphTier) -> &'static str {
        let level = match cell {
            Cell::Outside => return " ",
            Cell::Level(level) => usize::from(level.min(4)),
        };
        match (tier, self.depth) {
            (GlyphTier::Ascii, _) => [".", "-", "+", "*", "#"][level],
            (_, None) => ["-", "░", "▒", "▓", "█"][level],
            // The fonts of a console have no small square.
            (GlyphTier::Unicode, _) => "▄",
            _ => "■",
        }
    }
}

type Line = Vec<Seg>;

fn seg(text: impl Into<String>, token: Token) -> Seg {
    Seg {
        text: text.into(),
        ink: Ink::Theme(token),
        bold: false,
    }
}

fn bold(text: impl Into<String>, token: Token) -> Seg {
    Seg {
        text: text.into(),
        ink: Ink::Theme(token),
        bold: true,
    }
}

fn dim(text: impl Into<String>) -> Seg {
    seg(text, Token::Dim)
}

/// The built-in `spidair-minimal` theme, parsed once.
fn theme() -> &'static Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    THEME.get_or_init(Theme::default)
}

/// Paints the welcome into `area` of `buf` in the nerd tier, with the spider (see [`render_with`]).
pub fn render(buf: &mut Buffer, area: Rect, data: &WelcomeData, spider: &dyn Fn(&mut Buffer, Rect)) {
    let paint = Paint {
        depth: Some(Depth::TrueColor),
        light: false,
    };
    render_with(buf, area, data, GlyphTier::Nerd, paint, spider);
}

/// Paints the welcome into `area` of `buf` in the glyph tier `tier` (the TUI's icon mode, see [`GlyphTier`]). `spider`
/// paints the big spider into the rectangle it is given: 34 by 15 cells right of the margin in the nerd tier, or an
/// empty rectangle when the welcome is the one-line header or the tier draws no mascot (unicode and ascii).
pub fn render_with(
    buf: &mut Buffer,
    area: Rect,
    data: &WelcomeData,
    tier: GlyphTier,
    paint: Paint,
    spider: &dyn Fn(&mut Buffer, Rect),
) {
    if area.width < WELCOME_MIN_COLS {
        spider(buf, Rect::new(area.x, area.y, 0, 0));
        let header = for_tier(&header_line(&data.info.version, usize::from(area.width)), tier);
        draw(buf, area, area.x, area.y, &header, paint);
        return;
    }
    let scene = if tier == GlyphTier::Nerd {
        Rect::new(
            area.x.saturating_add(1),
            area.y,
            area.width.saturating_sub(1).min(SCENE_COLS),
            area.height.min(SCENE_ROWS),
        )
    } else {
        Rect::new(area.x, area.y, 0, 0)
    };
    spider(buf, scene);

    let laid = layout(usize::from(area.width), usize::from(area.height), data, tier, paint);
    for part in &laid.parts {
        let x = area.x.saturating_add(u16::try_from(part.x).unwrap_or(u16::MAX));
        for (i, row) in part.rows.iter().enumerate() {
            draw(buf, area, x, row_y(area.y, part.y + i), &for_tier(row, tier), paint);
        }
    }
}

/// The number of rows [`render`] uses at `width` with `data`: the scene or the side column, then the rows below.
pub fn height_for(width: u16, data: &WelcomeData) -> u16 {
    height_for_with(width, data, GlyphTier::Nerd)
}

/// [`height_for`] in the glyph tier `tier` (the rows of [`render_with`]).
pub fn height_for_with(width: u16, data: &WelcomeData, tier: GlyphTier) -> u16 {
    if width < WELCOME_MIN_COLS {
        return 1;
    }
    let paint = Paint {
        depth: None,
        light: false,
    };
    let laid = layout(usize::from(width), usize::MAX, data, tier, paint);
    u16::try_from(laid.height()).unwrap_or(u16::MAX)
}

/// `y` plus `i` rows, saturating.
fn row_y(y: u16, i: usize) -> u16 {
    y.saturating_add(u16::try_from(i).unwrap_or(u16::MAX))
}

/// The line in the ascii tier: every character becomes one ASCII character of the same width (`─` a dash, `█` the bar's
/// fill, `░` its gap, `·` and `…` a dot, `—` a dash), and any other non-ASCII character a `?`, so the columns keep their
/// widths and the tier draws nothing but ASCII. The unicode tier has other marks for the providers; the nerd tier keeps all.
fn for_tier(line: &[Seg], tier: GlyphTier) -> Line {
    if tier == GlyphTier::Nerd {
        return line.to_vec();
    }
    let ascii = tier == GlyphTier::Ascii;
    line.iter()
        .map(|s| Seg {
            text: s
                .text
                .chars()
                .map(|c| match c {
                    '○' => '!',
                    '●' if ascii => '*',
                    '●' => '•',
                    c if !ascii => c,
                    '─' | '—' => '-',
                    // The two halves of a bar differ in colour only.
                    '▄' if s.ink == Ink::Level(0) => '.',
                    '█' | '▄' => '#',
                    '░' | '·' | '…' => '.',
                    c if c.is_ascii() => c,
                    _ => '?',
                })
                .collect(),
            ..s.clone()
        })
        .collect()
}

/// Writes one line at (`x`, `y`), clipped to `area` and to the buffer.
fn draw(buf: &mut Buffer, area: Rect, x: u16, y: u16, line: &[Seg], paint: Paint) {
    let theme = theme();
    let right = area.right().min(buf.area.right());
    if y >= area.bottom().min(buf.area.bottom()) || x >= right {
        return;
    }
    let mut x = x;
    for s in line {
        if x >= right {
            break;
        }
        let mut style = match s.ink {
            Ink::Theme(token) => Style::new().fg(theme.color(token)),
            Ink::Level(level) => paint.level(level),
        };
        if s.bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        let room = usize::from(right.saturating_sub(x));
        x = buf.set_stringn(x, y, &s.text, room, style).0;
    }
}

/// A block of rows at a place of its own.
struct Part {
    x: usize,
    y: usize,
    rows: Vec<Line>,
}

/// The header and the sections, laid out for a width and a height.
struct Layout {
    parts: Vec<Part>,
    /// The rows of the spider.
    art_rows: usize,
}

impl Layout {
    fn height(&self) -> usize {
        let ends = self
            .parts
            .iter()
            .map(|p| if p.rows.is_empty() { 0 } else { p.y + p.rows.len() });
        ends.max().unwrap_or(0).max(self.art_rows)
    }
}

/// The columns of the left part: the spider's, or as many in the tiers without one.
const LEFT_COLS: usize = SCENE_COLS as usize;
/// The columns between the left part and the right one.
const GAP: usize = 4;

/// The sections with a blank row between them.
fn stack(sections: Vec<Vec<Line>>) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    for section in sections.into_iter().filter(|s| !s.is_empty()) {
        if !out.is_empty() {
            out.push(Vec::new());
        }
        out.extend(section);
    }
    out
}

/// What a screen too low for everything leaves out.
#[derive(Clone, Copy)]
struct Fit {
    /// The graph: cut in half it says nothing, so it is there whole or not at all.
    graph: bool,
    /// The second row of a session, its age and model.
    details: bool,
}

fn layout(width: usize, height: usize, data: &WelcomeData, tier: GlyphTier, paint: Paint) -> Layout {
    let all = Fit {
        graph: true,
        details: true,
    };
    let no_graph = Fit { graph: false, ..all };
    for what in [all, no_graph] {
        let laid = layout_with(width, data, tier, paint, what);
        if laid.height() <= height {
            return laid;
        }
    }
    let no_details = Fit {
        details: false,
        ..no_graph
    };
    let laid = layout_with(width, data, tier, paint, no_details);
    if laid.height() <= height {
        return laid;
    }
    low_layout(width, height, &Sections { data, tier })
}

/// The sections that every layout has, drawn for a width.
struct Sections<'a> {
    data: &'a WelcomeData,
    tier: GlyphTier,
}

impl Sections<'_> {
    /// The rows of the spider.
    fn art_rows(&self) -> usize {
        if self.tier == GlyphTier::Nerd {
            usize::from(SCENE_ROWS)
        } else {
            0
        }
    }

    /// Whether there are sessions to go on with.
    fn earlier(&self) -> bool {
        self.data.sessions.as_ref().is_some_and(|s| !s.is_empty())
    }

    fn resume(&self, w: usize, details: bool) -> Vec<Line> {
        let sessions = self.data.sessions.as_deref();
        let rows = |s| with_rule(rule("Resume", w, None), resume_rows(s, w, self.data.now_ms, details));
        sessions.map(rows).unwrap_or_default()
    }

    fn providers(&self, w: usize) -> Vec<Line> {
        let usage = self.data.usage.as_ref();
        usage.map(|u| provider_rows(u, w, self.data.now_ms)).unwrap_or_default()
    }

    /// The header block in `w` columns; `room` as in [`text_block`].
    fn head(&self, w: usize, room: usize) -> Vec<Line> {
        let pad = if w < 46 { " " } else { "  " };
        let rows = text_block(&self.data.info, pad, self.earlier(), w, room);
        rows.into_iter().map(|line| cut(line, w)).collect()
    }
}

/// A screen too low for the sessions under the spider (80 by 24): they stand beside it, then the providers where they still
/// fit. What does not fit is left out whole; nothing is below the edge, where nobody sees it.
fn low_layout(width: usize, height: usize, sections: &Sections<'_>) -> Layout {
    let art_rows = sections.art_rows();
    let nerd = art_rows > 0;
    let x = if nerd { ART_COLS + 2 } else { 0 };
    let w = width.saturating_sub(x + EDGE);
    // The first step needs the whole width on a narrow screen: it goes under the spider there.
    let step_below = nerd && width < WIDE_COLS;
    let below = if step_below {
        first_step(sections.earlier(), width.saturating_sub(1 + EDGE))
    } else {
        Vec::new()
    };
    let mut side = sections.head(w, if step_below { 0 } else { w });
    let room = height.saturating_sub(below.len());
    let fits = |side: &[Line], section: &[Line]| side.len() + 1 + section.len() <= room;
    let mut resume = sections.resume(w, true);
    if !fits(&side, &resume) {
        resume = sections.resume(w, false);
    }
    for section in [resume, sections.providers(w)] {
        if fits(&side, &section) {
            side = stack(vec![side, section]);
        }
    }
    let y = art_rows.max(side.len());
    Layout {
        parts: vec![Part { x, y: 0, rows: side }, Part { x: 1, y, rows: below }],
        art_rows,
    }
}

fn layout_with(width: usize, data: &WelcomeData, tier: GlyphTier, paint: Paint, what: Fit) -> Layout {
    let sections = Sections { data, tier };
    let nerd = tier == GlyphTier::Nerd;
    let art_rows = sections.art_rows();
    let earlier = sections.earlier();
    let resume = |w: usize| sections.resume(w, what.details);
    let providers = |w: usize| sections.providers(w);
    let head = |w: usize, room: usize| sections.head(w, room);
    let activity = |w: usize| {
        if what.graph {
            activity_rows(data.activity.as_ref(), w, tier, paint)
        } else {
            Vec::new()
        }
    };
    let side_x = if nerd { ART_COLS + GAP } else { 0 };
    let side_w = width.saturating_sub(side_x + EDGE);
    // The blank column before the spider goes on under it.
    let left_x = usize::from(nerd);
    let full = width.saturating_sub(left_x + EDGE);
    if width < WIDE_COLS {
        // Narrow: the providers beside the spider where their figures fit, everything else under both.
        let x = if nerd { ART_COLS + 2 } else { 0 };
        let w = width.saturating_sub(x + EDGE);
        let beside = nerd && data.usage.as_ref().is_some_and(|u| quotas_fit(u, w));
        let side = stack(vec![head(w, 0), if beside { providers(w) } else { Vec::new() }]);
        let y = art_rows.max(side.len()) + usize::from(!nerd);
        let own = if beside { Vec::new() } else { providers(full) };
        let below = stack(vec![first_step(earlier, full), activity(full), own, resume(full)]);
        return Layout {
            parts: vec![
                Part { x, y: 0, rows: side },
                Part {
                    x: left_x,
                    y,
                    rows: below,
                },
            ],
            art_rows,
        };
    }
    if !nerd {
        // No spider to stand beside: one column, with the sessions and the providers next to each other in it.
        let rest = full.saturating_sub(LEFT_COLS + GAP);
        let two = columns(&[(resume(LEFT_COLS), LEFT_COLS), (providers(rest), rest)], GAP);
        let rows = stack(vec![head(full, full), activity(full), two]);
        return Layout {
            parts: vec![Part { x: 0, y: 0, rows }],
            art_rows,
        };
    }
    // Wide: the header, the graph and the providers beside the spider, the sessions under it.
    let right = stack(vec![head(side_w, side_w), activity(side_w), providers(side_w)]);
    let left = resume(LEFT_COLS);
    Layout {
        parts: vec![
            Part {
                x: side_x,
                y: 1,
                rows: right,
            },
            Part {
                x: 1,
                y: art_rows + 1,
                rows: left,
            },
        ],
        art_rows,
    }
}

/// The first step and the hints on rows of their own.
fn first_step(earlier: bool, width: usize) -> Vec<Line> {
    vec![
        vec![seg(FIRST_STEP, Token::Text)],
        hints(&format!(" {DOT} "), earlier, width),
    ]
}

/// The header block: the wordmark, a rule, the version and model, the facts, what to do first, and the hotkey hints.
/// `w`: the columns of the block. `earlier`: there are sessions to resume. `room`: the columns for the hints; 0 leaves them and the first step out.
fn text_block(info: &WelcomeInfo, pad: &str, earlier: bool, w: usize, room: usize) -> Vec<Line> {
    let sep = format!("{pad}{DOT}{pad}");
    let mut facts = plural(info.extensions, "extension");
    // No context file is no news to somebody who has none.
    if info.context_files > 0 {
        facts = format!("{facts}{sep}{}", plural(info.context_files, "context file"));
    }
    let mut head = vec![dim(format!("v{}", info.version))];
    let mut facts = vec![dim(facts)];
    if let Some(model) = &info.model {
        let model = seg(trunc(model, w), Token::Muted);
        if line_width(&head) + sep.width() + model.text.width() <= w {
            head.extend([dim(sep.clone()), model]);
        } else {
            // No room for both: the model has the row, and the version goes to the facts.
            let version = std::mem::replace(&mut head, vec![model]);
            let whole = [version.clone(), vec![dim(sep.clone())], facts].concat();
            facts = if line_width(&whole) <= w { whole } else { version };
        }
    }
    let mut lines = vec![
        vec![bold("s p i d a i r", Token::Accent)],
        vec![seg("─────────────", Token::Border)],
        head,
        facts,
    ];
    if room > 0 {
        lines.extend([
            Vec::new(),
            vec![seg(FIRST_STEP, Token::Text)],
            hints(&sep, earlier, room),
        ]);
    }
    lines
}

/// The blank column at the right edge.
const EDGE: usize = 1;

/// What a person who has never seen the screen does first.
const FIRST_STEP: &str = "Type a task and press enter to start.";

/// The keys worth knowing before the first message, as many as fit in `room` columns; the resume key only with a session to
/// resume.
fn hints(sep: &str, earlier: bool, room: usize) -> Line {
    let mut line = Line::new();
    let resume = earlier.then_some("alt+1-3 resume");
    for hint in ["/ commands", "/hotkeys", "ctrl+l model", "alt+\\ panel"]
        .into_iter()
        .chain(resume)
    {
        let mut next = line.clone();
        if !next.is_empty() {
            next.push(dim(sep.to_owned()));
        }
        next.push(seg(hint, Token::Muted));
        // Whole hints only.
        if line_width(&next) > room {
            break;
        }
        line = next;
    }
    line
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// The one-line header shown below [`WELCOME_MIN_COLS`] (`headerLine` of format.ts): the hints drop from the right
/// until the line fits.
fn header_line(version: &str, width: usize) -> Line {
    let hints = ["/hotkeys", "ctrl+l model", "esc interrupt", "alt+\\ panel"];
    let head = vec![bold("spidair", Token::Accent), dim(format!(" v{version}"))];
    for n in (0..=hints.len()).rev() {
        let mut line = head.clone();
        for h in &hints[..n] {
            line.push(dim(format!("  {DOT}  ")));
            line.push(dim(*h));
        }
        if line_width(&line) <= width {
            return line;
        }
    }
    cut(head, width)
}

fn resume_rows(sessions: &[WelcomeSession], w: usize, now: u64, details: bool) -> Vec<Line> {
    if sessions.is_empty() {
        return vec![vec![dim("no earlier sessions")], vec![dim("(in this folder)")]];
    }
    let mut rows = Vec::new();
    for (i, s) in sessions.iter().take(RESUME_SLOTS).enumerate() {
        // The alt+N key resumes the row (the app's welcome keys, `App::welcome_resume`): the hint is the row's own.
        let hint = format!("alt+{} ", i + 1);
        let title = trunc(&s.title, w.saturating_sub(hint.len()));
        let title = if title.is_empty() {
            "(untitled)".to_owned()
        } else {
            title
        };
        let color = if s.named { Token::Text } else { Token::Muted };
        rows.push(vec![dim(hint), seg(title, color)]);
        if !details {
            continue;
        }
        let when = age(s.mtime_ms, now);
        let model = s.model.as_deref().unwrap_or("—");
        let room = w.saturating_sub(9 + UnicodeWidthStr::width(when.as_str()));
        rows.push(vec![
            dim(format!("      {when}")),
            dim(format!(" · {}", trunc(model, room))),
        ]);
    }
    rows
}

/// A square of the graph's legend and the words around it: `less ■■■■■ more`.
fn legend(tier: GlyphTier, paint: Paint) -> Line {
    let mut line = vec![dim("less ")];
    line.extend((0..=4).map(|level| cell_seg(Cell::Level(level), tier, paint)));
    line.push(dim(" more"));
    line
}

fn cell_seg(cell: Cell, tier: GlyphTier, paint: Paint) -> Seg {
    let sign = paint.sign(cell, tier);
    match cell {
        Cell::Level(level) => Seg {
            text: sign.to_owned(),
            ink: Ink::Level(level),
            bold: false,
        },
        Cell::Outside => dim(sign),
    }
}

/// `n` with a comma between each three digits.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn counted(n: u64, one: &str) -> String {
    format!("{} {one}{}", grouped(n), if n == 1 { "" } else { "s" })
}

/// The Activity section, `w` columns wide: what a cell counts, the months, the week's seven rows, the totals and the
/// legend.
fn activity_rows(activity: Option<&Activity>, w: usize, tier: GlyphTier, paint: Paint) -> Vec<Line> {
    // Not read yet: the section comes when it is.
    let Some(activity) = activity else { return Vec::new() };
    let room = w.saturating_sub("─ Activity".width() + 5);
    let note = [
        "answers of the models a day, with subagents",
        "answers a day, with subagents",
        "answers a day",
    ];
    let note = note.into_iter().find(|n| n.width() <= room);
    let heading = rule("Activity", w, note);
    if activity.days.is_empty() {
        let text = if activity.counting {
            "Counting your sessions for the first time."
        } else {
            "Each day you work with spidair fills a square here."
        };
        let mut out = vec![heading];
        out.extend(wrapped(text, w).into_iter().map(|l| vec![dim(l)]));
        return out;
    }
    let graph = Graph::new(activity, activity::weeks_in(w));
    let mut months = String::new();
    for &(week, name) in &graph.months {
        let at = 4 + week * 2;
        months.push_str(&" ".repeat(at.saturating_sub(months.len())));
        months.push_str(name);
    }
    let mut out = vec![heading, vec![dim(months)]];
    for (row, cells) in graph.rows.iter().enumerate() {
        let label = ["Mon ", "    ", "Wed ", "    ", "Fri ", "    ", "    "][row];
        let mut line = vec![dim(label)];
        for (i, &cell) in cells.iter().enumerate() {
            if i > 0 {
                line.push(dim(" "));
            }
            line.push(cell_seg(cell, tier, paint));
        }
        out.push(trim_end(line));
    }
    let legend = legend(tier, paint);
    let t = activity::totals(&graph.shown);
    let mut facts = vec![counted(t.active as u64, "active day")];
    if t.streak > 1 {
        facts.push(format!("{} in a row", t.streak));
    }
    facts.extend([counted(t.sessions, "session"), counted(t.answers, "answer")]);
    if t.cost >= 1.0 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a positive amount for display"
        )]
        facts.push(format!("${} at API prices", grouped(t.cost.round() as u64)));
    }
    let mut totals = vec![seg(facts[0].clone(), Token::Text)];
    for fact in &facts[1..] {
        let next = format!(" {DOT} {fact}");
        if line_width(&totals) + next.width() > w {
            break;
        }
        totals.push(dim(next));
    }
    if line_width(&totals) + 3 + line_width(&legend) <= w {
        let gap = w - line_width(&totals) - line_width(&legend);
        totals.push(dim(" ".repeat(gap)));
        totals.extend(legend);
        out.push(totals);
    } else {
        out.push(cut(totals, w));
        out.push(cut(legend, w));
    }
    out
}

/// `text` broken between words to `w` columns.
fn wrapped(text: &str, w: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    for word in text.split(' ') {
        let last = out.last_mut().map_or(0, |l| l.width());
        if last > 0 && last + 1 + word.width() > w {
            out.push(word.to_owned());
        } else if let Some(line) = out.last_mut() {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    out
}

/// How the table of quota windows is written, from the widest to the narrowest.
#[derive(Clone, Copy, PartialEq)]
struct Windows {
    /// On the provider's own row, not under it.
    beside: bool,
    /// The columns of a bar; 0 for none.
    bar: usize,
    /// With the time to the reset.
    reset: bool,
    /// The columns between two windows.
    gap: usize,
}

const WINDOWS: [Windows; 7] = [
    windows(true, 8, true, 3),
    windows(true, 5, true, 2),
    windows(true, 0, true, 2),
    windows(false, 8, true, 3),
    windows(false, 5, true, 2),
    windows(false, 0, true, 2),
    windows(false, 0, false, 1),
];

const fn windows(beside: bool, bar: usize, reset: bool, gap: usize) -> Windows {
    Windows {
        beside,
        bar,
        reset,
        gap,
    }
}

impl Windows {
    /// The columns of one window: the bar, the share and the time, and no less than the word `reset`.
    fn cell(self) -> usize {
        let share = if self.bar > 0 { self.bar + 5 } else { 4 };
        (share + if self.reset { 4 } else { 0 }).max(5)
    }
}

/// The columns between a provider's name and what stands beside it.
const NAME_GAP: usize = 2;

/// The windows that some provider of `rows` has, as indices into [`WelcomeProvider::slots`].
fn shown_windows(rows: &[&WelcomeProvider]) -> Vec<usize> {
    (0..3)
        .filter(|&i| rows.iter().any(|p| in_table(p) && p.slots[i].is_some()))
        .collect()
}

/// Whether `p` is a row of the table of quota windows.
fn in_table(p: &WelcomeProvider) -> bool {
    p.access != Access::Expired && p.slots.iter().any(Option::is_some)
}

/// The columns of the table in `style`: the names (or the indent under them) and `shown` windows.
fn table_width(style: Windows, name_w: usize, shown: usize) -> usize {
    let before = if style.beside { name_w + NAME_GAP } else { NAME_GAP };
    before + shown * style.cell() + shown.saturating_sub(1) * style.gap
}

/// Whether the quotas of `u` can stand in `w` columns, stacked, without losing a figure.
fn quotas_fit(u: &WelcomeUsage, w: usize) -> bool {
    let all: Vec<&WelcomeProvider> = u.providers.iter().collect();
    table_width(WINDOWS[5], 0, shown_windows(&all).len()) <= w
}

/// The Usage section: one table of the quota windows that were read before, then the providers that have something else
/// to say, then the names of the rest. Nothing is fetched for it: the heading says how old the numbers are.
fn provider_rows(u: &WelcomeUsage, w: usize, now: u64) -> Vec<Line> {
    if u.providers.is_empty() {
        return vec![
            rule("Usage", w, None),
            vec![dim("none connected yet")],
            vec![dim(trunc("/login connects one", w))],
        ];
    }
    let (rows, ready): (Vec<_>, Vec<_>) = u
        .providers
        .iter()
        .partition(|p| p.access == Access::Expired || p.note.is_some() || p.slots.iter().any(Option::is_some));
    let shown = shown_windows(&rows);
    let name_w = rows.iter().map(|p| p.label.width()).max().unwrap_or(0).min(20);
    let style = WINDOWS
        .into_iter()
        .find(|&style| table_width(style, name_w, shown.len()) <= w)
        .unwrap_or(WINDOWS[6]);
    let figures = rows.iter().any(|p| p.access != Access::Expired);
    let mut out = vec![usage_rule(w, u.fetched_at_ms.filter(|_| figures), now)];
    if !shown.is_empty() {
        out.push(cut(window_names(style, name_w, &shown), w));
    }
    for p in &rows {
        out.extend(provider_row(p, style, name_w, &shown, w, now));
    }
    out.extend(ready_rows(&ready, !rows.is_empty(), w));
    if !shown.is_empty() {
        let legend = if style.reset {
            "figures: share used and time to the reset"
        } else {
            "figures: share used"
        };
        out.extend(wrapped(legend, w).into_iter().map(|text| vec![dim(text)]));
    }
    out
}

/// `─ Usage ──────── updated 1m ago`: the age at the right end, shortened or left out where it does not fit.
fn usage_rule(w: usize, fetched_at_ms: Option<u64>, now: u64) -> Line {
    let plain = rule("Usage", w, None);
    let Some(at) = fetched_at_ms else { return plain };
    let when = format!("{} ago", age(at, now)).replace("now ago", "now");
    let room = w.saturating_sub("─ Usage ─ ".width());
    let Some(note) = [format!("updated {when}"), when]
        .into_iter()
        .find(|note| note.width() <= room)
    else {
        return plain;
    };
    let mut line = rule("Usage", w.saturating_sub(note.width() + 1), None);
    line.push(dim(format!(" {note}")));
    line
}

/// The one header row of the table: `5 hours   week   month`, short where a window is narrow.
fn window_names(style: Windows, name_w: usize, shown: &[usize]) -> Line {
    let names = if style.cell() >= 7 {
        ["5 hours", "week", "month"]
    } else {
        ["5h", "wk", "mo"]
    };
    let before = if style.beside { name_w + NAME_GAP } else { NAME_GAP };
    let mut line = vec![dim(" ".repeat(before))];
    for (n, &i) in shown.iter().enumerate() {
        if n > 0 {
            line.push(dim(" ".repeat(style.gap)));
        }
        let width = if n + 1 < shown.len() { style.cell() } else { 0 };
        line.push(dim(format!("{:<width$}", names[i])));
    }
    trim_end(line)
}

/// The rows of a provider with windows, a balance, or a login that is over.
fn provider_row(p: &WelcomeProvider, style: Windows, name_w: usize, shown: &[usize], w: usize, now: u64) -> Vec<Line> {
    let expired = p.access == Access::Expired;
    // Padded to cells, not characters: `{:<width$}` counts a wide character once.
    let name = |width: usize| {
        let mut label = trunc(&p.label, width.max(1));
        label.push_str(&" ".repeat(width.saturating_sub(label.width())));
        seg(label, Token::Text)
    };
    if in_table(p) {
        let windows = windows_line(p, style, shown, now);
        return if style.beside {
            let mut line = vec![name(name_w), dim(" ".repeat(NAME_GAP))];
            line.extend(windows);
            vec![cut(trim_end(line), w)]
        } else {
            vec![
                trim_end(vec![name(p.label.width().min(w))]),
                cut([vec![dim(" ".repeat(NAME_GAP))], windows].concat(), w),
            ]
        };
    }
    let (text, token) = if expired {
        ("signed out: sign in again with /login", Token::Warning)
    } else {
        (p.note.as_deref().unwrap_or_default(), Token::Dim)
    };
    if name_w + NAME_GAP + text.width() <= w {
        return vec![vec![name(name_w), dim(" ".repeat(NAME_GAP)), seg(text, token)]];
    }
    let mut out = vec![trim_end(vec![name(p.label.width().min(w))])];
    let room = w.saturating_sub(NAME_GAP);
    out.extend(
        wrapped(text, room)
            .into_iter()
            .map(|part| vec![dim(" ".repeat(NAME_GAP)), seg(trunc(&part, room), token)]),
    );
    out
}

/// `Also ready: a, b, c` for the providers with no figure, broken between names.
fn ready_rows(ready: &[&WelcomeProvider], more: bool, w: usize) -> Vec<Line> {
    if ready.is_empty() {
        return Vec::new();
    }
    let mut row: Line = vec![dim(if more { "Also ready:" } else { "Ready:" })];
    let mut rows = Vec::new();
    for (i, p) in ready.iter().enumerate() {
        let comma = if i + 1 < ready.len() { "," } else { "" };
        let label = trunc(&p.label, w.saturating_sub(NAME_GAP + comma.len()));
        let item = format!("{label}{comma}");
        if line_width(&row) + 1 + item.width() > w {
            rows.push(std::mem::replace(&mut row, vec![dim(" ")]));
        }
        row.push(dim(" "));
        row.push(seg(item, Token::Muted));
    }
    rows.push(row);
    rows
}

/// The cells of `p` under the `shown` windows; a window it does not have stays blank.
fn windows_line(p: &WelcomeProvider, style: Windows, shown: &[usize], now: u64) -> Line {
    let mut line = Vec::new();
    for (n, &i) in shown.iter().enumerate() {
        if n > 0 {
            line.push(dim(" ".repeat(style.gap)));
        }
        let cell = p.slots[i]
            .as_ref()
            .map_or_else(Vec::new, |slot| window_cell(slot, style, now));
        line.extend(fit(&cell, style.cell()));
    }
    trim_end(line)
}

/// One window: its bar, the used share and the time to the reset.
fn window_cell(slot: &UsageSlot, style: Windows, now: u64) -> Line {
    // A window that has begun anew since it was read: the old share says nothing.
    if slot.resets_at_ms.is_some_and(|at| at <= now) {
        return vec![dim("reset")];
    }
    let pct = pct_of(slot.pct);
    let color = if slot.limited || slot.pct >= 90.0 {
        Token::Error
    } else if slot.pct >= 70.0 {
        Token::Warning
    } else {
        Token::Accent
    };
    let mut line = Vec::new();
    if style.bar > 0 {
        // Neither a used window looks empty nor one with something left looks full.
        let filled = match pct {
            0 => 0,
            100 => style.bar,
            _ => ((pct as usize * style.bar + 50) / 100).clamp(1, style.bar - 1),
        };
        line.push(seg("▄".repeat(filled), color));
        line.push(Seg {
            text: "▄".repeat(style.bar - filled),
            ink: Ink::Level(0),
            bold: false,
        });
        line.push(seg(format!("{pct:>4}%"), color));
    } else {
        line.push(seg(format!("{pct:>3}%"), color));
    }
    let when = until(slot.resets_at_ms, now, true);
    if style.reset && !when.is_empty() {
        line.push(dim(format!(" {when:<3}")));
    }
    line
}

/// `Math.round` of a usage percentage, clamped to 0..=100.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0..=100 before the cast"
)]
fn pct_of(v: f64) -> u32 {
    v.clamp(0.0, 100.0).round() as u32
}

/// A rule with a title and an optional grey note: `─ Title  note ───────`, `w` cells wide.
fn rule(title: &str, w: usize, extra: Option<&str>) -> Line {
    let mut line = vec![seg("─ ", Token::Border), bold(title, Token::Muted)];
    // The two-cell gap and the space before the fill are kept, so the note is cut to the room after the title.
    let room = w.saturating_sub(line_width(&line) + 3);
    if let Some(note) = extra.filter(|_| room > 0) {
        let shown = trunc(note, room);
        if !shown.is_empty() {
            line.push(dim(format!("  {shown}")));
        }
    }
    line.push(dim(" "));
    let used = line_width(&line);
    if used < w {
        line.push(seg("─".repeat(w.saturating_sub(used)), Token::Border));
    }
    fit(&line, w)
}

/// The rule line followed by its rows, as one column.
fn with_rule(rule_line: Line, rows: Vec<Line>) -> Vec<Line> {
    let mut out = vec![rule_line];
    out.extend(rows);
    out
}

/// Columns side by side: each cut or padded to its width, `gap` spaces apart, trailing blanks dropped.
fn columns(cols: &[(Vec<Line>, usize)], gap: usize) -> Vec<Line> {
    let n = cols.iter().map(|(rows, _)| rows.len()).max().unwrap_or(0);
    (0..n)
        .map(|r| {
            let mut line = Vec::new();
            for (i, (rows, w)) in cols.iter().enumerate() {
                if i > 0 {
                    line.push(dim(" ".repeat(gap)));
                }
                let row: &[Seg] = rows.get(r).map_or(&[], Vec::as_slice);
                line.extend(fit(row, *w));
            }
            trim_end(line)
        })
        .collect()
}

/// The line cut or padded (with dim spaces) to exactly `n` cells.
fn fit(line: &[Seg], n: usize) -> Line {
    let mut out = Vec::new();
    let mut left = n;
    for s in line {
        if left == 0 {
            break;
        }
        let w = UnicodeWidthStr::width(s.text.as_str());
        if w <= left {
            out.push(s.clone());
            left -= w;
        } else {
            let cut_text = trunc(&s.text, left);
            left = left.saturating_sub(UnicodeWidthStr::width(cut_text.as_str()));
            out.push(Seg {
                text: cut_text,
                ..s.clone()
            });
            break;
        }
    }
    if left > 0 {
        out.push(dim(" ".repeat(left)));
    }
    out
}

fn trim_end(mut line: Line) -> Line {
    while line.last().is_some_and(|s| s.text.trim().is_empty()) {
        line.pop();
    }
    line
}

/// The line cut to its first `n` cells.
fn cut(line: Line, n: usize) -> Line {
    let mut out = Vec::new();
    let mut left = n;
    for s in line {
        if left == 0 {
            break;
        }
        // Measured as the whole piece, the way `fit` and the rows' widths measure it: a control character is 0 cells
        // alone but can count with the character after it.
        let mut piece = String::new();
        for ch in s.text.chars() {
            piece.push(ch);
            if UnicodeWidthStr::width(piece.as_str()) > left {
                piece.pop();
                break;
            }
        }
        left -= UnicodeWidthStr::width(piece.as_str());
        if !piece.is_empty() {
            out.push(Seg { text: piece, ..s });
        }
    }
    out
}

fn line_width(line: &[Seg]) -> usize {
    line.iter().map(|s| UnicodeWidthStr::width(s.text.as_str())).sum()
}

/// The text flattened (whitespace runs become one space) and cut to `n` cells, with `…` when cut.
fn trunc(s: &str, n: usize) -> String {
    if n == 0 {
        return String::new();
    }
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if UnicodeWidthStr::width(flat.as_str()) <= n {
        return flat;
    }
    let mut out = String::new();
    for ch in flat.chars() {
        out.push(ch);
        // Measured as the whole string, the same way `fit` measures the cut: a per-character sum can differ (U+FE0F
        // after an emoji is 0 cells alone and 2 with its base), and the cut must never be wider than `n`.
        if UnicodeWidthStr::width(format!("{out}…").as_str()) > n {
            out.pop();
            break;
        }
    }
    out.push('…');
    out
}

/// Time since `ms`: `now`, `5m`, `3h`, `2d`.
fn age(ms: u64, now: u64) -> String {
    let m = now.saturating_sub(ms) / 60_000;
    if m < 1 {
        return "now".to_owned();
    }
    if m < 60 {
        return format!("{m}m");
    }
    let h = m / 60;
    if h < 24 {
        return format!("{h}h");
    }
    format!("{}d", h / 24)
}

/// Time to a reset: `6d 15h`, `4h 36m`, `5m`; `compact` keeps the first part. `reset` once it has passed, empty when
/// unknown.
fn until(at_ms: Option<u64>, now: u64, compact: bool) -> String {
    let Some(at) = at_ms else {
        return String::new();
    };
    if at <= now {
        return "reset".to_owned();
    }
    let s = at.saturating_sub(now) / 1000;
    let (m, h) = (s / 60, s / 3600);
    let d = h / 24;
    let full = if d > 0 {
        format!("{d}d {}h", h % 24)
    } else if h > 0 {
        format!("{h}h {}m", m % 60)
    } else {
        format!("{m}m")
    };
    if compact {
        full.split(' ').next().unwrap_or_default().to_owned()
    } else {
        full
    }
}

#[cfg(test)]
mod hostile {
    use proptest::prelude::*;
    use spidair_testkit::hostile::{cases, hostile_text};

    use super::*;
    use crate::welcome_data::{DayUse, UsageSlot};

    const NOW: u64 = 1_800_000_000_000;

    /// Every text field of the screen holds `t`, so each row is built from the hostile string.
    fn data(t: &str, sessions: usize) -> WelcomeData {
        let session = |i: usize| WelcomeSession {
            id: format!("id-{i}"),
            title: format!("{i} {t}"),
            named: i.is_multiple_of(2),
            model: Some(t.to_owned()),
            mtime_ms: NOW - 600_000 * i as u64,
        };
        WelcomeData {
            info: WelcomeInfo {
                version: t.to_owned(),
                model: Some(t.to_owned()),
                extensions: 2,
                context_files: 1,
            },
            now_ms: NOW,
            sessions: Some((0..sessions).map(session).collect()),
            activity: Some(Activity {
                first_day: 20_000,
                today: 20_100,
                days: vec![
                    DayUse {
                        answers: u64::from(u32::MAX),
                        sessions: 1_000_000,
                        runs: 1,
                        cost_usd: 1e9,
                    };
                    101
                ],
                counting: false,
            }),
            usage: Some(WelcomeUsage {
                fetched_at_ms: Some(NOW - 60_000),
                providers: [Access::SignedIn, Access::Expired, Access::Key, Access::Open]
                    .into_iter()
                    .enumerate()
                    .map(|(i, access)| WelcomeProvider {
                        label: t.to_owned(),
                        access,
                        slots: std::array::from_fn(|slot| {
                            (i == 0 || (i == 2 && slot == 1)).then_some(UsageSlot {
                                pct: 42.0,
                                resets_at_ms: Some(NOW + 3_600_000),
                                limited: slot == 2,
                            })
                        }),
                        note: (i < 2).then(|| t.to_owned()),
                    })
                    .collect(),
            }),
        }
    }

    proptest! {
        #![proptest_config(cases())]

        /// `trunc` never returns more cells than asked, for any text and width.
        #[test]
        fn trunc_fits_the_room(text in hostile_text(), n in 0usize..80) {
            prop_assert!(UnicodeWidthStr::width(trunc(&text, n).as_str()) <= n);
        }

        /// `fit` pads or cuts every line to exactly the width: no underflow, no overlong line.
        #[test]
        fn fit_is_exactly_the_width(parts in prop::collection::vec(hostile_text(), 0..6), n in 0usize..120) {
            let line: Line = parts.iter().map(|p| seg(p.as_str(), Token::Text)).collect();
            prop_assert_eq!(line_width(&fit(&line, n)), n);
        }

        /// `cut` keeps at most the first `n` cells of a line.
        #[test]
        fn cut_fits_the_room(parts in prop::collection::vec(hostile_text(), 0..6), n in 0usize..120) {
            let line: Line = parts.iter().map(|p| seg(p.as_str(), Token::Text)).collect();
            prop_assert!(line_width(&cut(line, n)) <= n);
        }

        /// Columns side by side never add up to more than their widths and gaps.
        #[test]
        fn columns_fit_their_widths(
            a in prop::collection::vec(hostile_text(), 0..4),
            b in prop::collection::vec(hostile_text(), 0..4),
            wa in 0usize..60,
            wb in 0usize..60,
            gap in 0usize..4,
        ) {
            let rows = |v: &[String]| v.iter().map(|t| vec![seg(t.as_str(), Token::Text)]).collect::<Vec<Line>>();
            for row in columns(&[(rows(&a), wa), (rows(&b), wb)], gap) {
                prop_assert!(line_width(&row) <= wa + wb + gap);
            }
        }

        /// The layout at every width the screen uses it (from [`WELCOME_MIN_COLS`]) in every tier: no row of a
        /// part goes past the right edge. Narrower, the screen is the one-line header, which must fit too.
        #[test]
        fn layout_rows_fit_the_width(t in hostile_text(), sessions in 0usize..=4, width in 0usize..=200) {
            prop_assert!(line_width(&header_line(&t, width)) <= width, "header wider than {width}");
            if width < usize::from(WELCOME_MIN_COLS) {
                return Ok(());
            }
            for tier in [GlyphTier::Nerd, GlyphTier::Unicode, GlyphTier::Ascii] {
                let paint = Paint { depth: None, light: false };
                for height in [usize::MAX, 20] {
                    let laid = layout(width, height, &data(&t, sessions), tier, paint);
                    for (part, row) in laid.parts.iter().flat_map(|part| part.rows.iter().map(move |row| (part, row))) {
                        prop_assert!(part.x + line_width(row) <= width, "row {} at {} > {width}", line_width(row), part.x);
                    }
                }
            }
        }

        /// The drawn screen at any width and height (1..=60) never panics, with the hostile data.
        #[test]
        fn render_and_height_do_not_panic(t in hostile_text(), sessions in 0usize..=4, width in 0u16..=200, height in 1u16..=60) {
            let d = data(&t, sessions);
            let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
            render(&mut buf, Rect::new(0, 0, width, height), &d, &|_, _| {});
            let _ = height_for(width, &d);
        }
    }

    /// A provider name with wide characters keeps its rows inside the part: the padding counts cells.
    #[test]
    fn a_wide_provider_name_keeps_its_rows_inside_the_screen() {
        let t = "中文wordywordywordywordywordywordywordywordywordyw";
        for width in usize::from(WELCOME_MIN_COLS)..=200 {
            for height in [usize::MAX, 20] {
                let paint = Paint {
                    depth: None,
                    light: false,
                };
                let laid = layout(width, height, &data(t, 0), GlyphTier::Nerd, paint);
                let mut rows = laid
                    .parts
                    .iter()
                    .flat_map(|p| p.rows.iter().map(|row| p.x + line_width(row)));
                let over = rows.find(|end| *end > width);
                assert_eq!(over, None, "a row ends past the {width} columns");
            }
        }
    }

    fn paint(d: &WelcomeData, width: u16, height: u16) -> Buffer {
        let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
        render(&mut buf, Rect::new(0, 0, width, height), d, &|_, _| {});
        buf
    }

    /// Draws `d` at every width from 0 to 200 and every height from 1 to 60.
    fn paint_every_size(d: &WelcomeData) {
        for width in 0_u16..=200 {
            for height in 1_u16..=60 {
                paint(d, width, height);
            }
        }
    }

    /// Every width from 0 to 200 and every height from 1 to 60, once, with one hostile title and text that carry the
    /// classes that broke the screen: a variation-selector emoji, guillemets, CJK, fullwidth letters and a path.
    #[test]
    fn every_size_paints_the_hostile_corpus() {
        let corpus = data("»rename 🎟\u{FE0F} 中文 ｆｕｌｌ a/b", 3);
        paint_every_size(&corpus);
        let painted = paint(&corpus, 200, 60);
        let wide: String = painted.content.iter().map(ratatui::buffer::Cell::symbol).collect();
        for part in ["»rename", "中", "ｆ"] {
            assert!(wide.contains(part), "{part} is not on the screen: {wide}");
        }
    }
}

#[cfg(test)]
mod tests_mutants {
    use super::*;
    use crate::welcome_data::{Activity, DayUse, UsageSlot, placeholder};

    const NOW: u64 = 1_800_000_000_000;

    fn text(line: &Line) -> String {
        line.iter().map(|s| s.text.as_str()).collect()
    }

    fn lines_text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(text).collect()
    }

    fn provider(label: &str, access: Access) -> WelcomeProvider {
        WelcomeProvider {
            label: label.to_owned(),
            access,
            slots: [None, None, None],
            note: None,
        }
    }

    fn slot(pct: f64, limited: bool, resets_at_ms: Option<u64>) -> UsageSlot {
        UsageSlot {
            pct,
            resets_at_ms,
            limited,
        }
    }

    fn act(answers: &[u64]) -> Activity {
        let first = 20_000;
        Activity {
            first_day: first,
            today: first + i32::try_from(answers.len()).unwrap_or(0) - 1,
            days: answers
                .iter()
                .map(|&a| DayUse {
                    answers: a,
                    sessions: 1,
                    runs: 1,
                    cost_usd: 0.0,
                })
                .collect(),
            counting: false,
        }
    }

    fn data_with(sessions: usize, providers: usize) -> WelcomeData {
        let sessions = (0..sessions)
            .map(|i| WelcomeSession {
                id: format!("s{i}"),
                title: format!("session {i}"),
                named: false,
                model: Some("m".into()),
                mtime_ms: NOW,
            })
            .collect();
        let providers = (0..providers)
            .map(|i| provider(&format!("P{i}"), Access::Key))
            .collect();
        WelcomeData {
            info: WelcomeInfo {
                version: "1.2.3".into(),
                model: Some("model".into()),
                extensions: 2,
                context_files: 1,
            },
            now_ms: NOW,
            sessions: Some(sessions),
            activity: None,
            usage: Some(WelcomeUsage {
                fetched_at_ms: None,
                providers,
            }),
        }
    }

    #[test]
    fn paint_level_colours_every_grade_in_each_depth() {
        let dark = theme().color(Token::Dim);
        let accent = theme().color(Token::Accent);
        for level in 0..=4u8 {
            let at = usize::from(level);
            let rgb = |steps: [[u8; 3]; 5]| Style::new().fg(Color::Rgb(steps[at][0], steps[at][1], steps[at][2]));
            assert_eq!(
                Paint {
                    depth: Some(Depth::TrueColor),
                    light: false
                }
                .level(level),
                rgb(STEPS_DARK)
            );
            assert_eq!(
                Paint {
                    depth: Some(Depth::TrueColor),
                    light: true
                }
                .level(level),
                rgb(STEPS_LIGHT)
            );
            assert_eq!(
                Paint {
                    depth: Some(Depth::Ansi256),
                    light: false
                }
                .level(level),
                Style::new().fg(Color::Indexed(STEPS_DARK_256[at]))
            );
            assert_eq!(
                Paint {
                    depth: Some(Depth::Ansi256),
                    light: true
                }
                .level(level),
                Style::new().fg(Color::Indexed(STEPS_LIGHT_256[at]))
            );
        }
        let none_dark = Paint {
            depth: None,
            light: false,
        };
        assert_eq!(
            none_dark.level(0),
            Style::new().fg(dark),
            "level 0 is dim without colour depth"
        );
        assert_eq!(none_dark.level(1), Style::new().fg(accent), "a level above is accent");
    }

    #[test]
    fn the_header_pad_is_one_space_before_46_columns_and_two_from_it() {
        let mut d = placeholder();
        d.info.extensions = 2;
        d.info.context_files = 1;
        d.info.model = None;
        let sections = Sections {
            data: &d,
            tier: GlyphTier::Ascii,
        };
        let facts = |w: usize| -> String {
            sections
                .head(w, 0)
                .iter()
                .map(text)
                .find(|l| l.contains("extensions"))
                .expect("the facts row")
        };
        assert!(facts(45).contains(" · "), "{}", facts(45));
        assert!(!facts(45).contains("  ·  "));
        assert!(facts(46).contains("  ·  "), "{}", facts(46));
    }

    #[test]
    fn a_low_screen_puts_the_facts_by_the_tier_and_the_width() {
        let d = data_with(0, 0);
        let ascii = low_layout(
            80,
            20,
            &Sections {
                data: &d,
                tier: GlyphTier::Ascii,
            },
        );
        assert_eq!(ascii.parts[0].x, 0, "no spider, no art column");
        let nerd = |w: usize| {
            low_layout(
                w,
                20,
                &Sections {
                    data: &d,
                    tier: GlyphTier::Nerd,
                },
            )
        };
        for w in [96, 100] {
            let laid = nerd(w);
            assert!(
                laid.parts[1].rows.is_empty(),
                "wide beside the spider: the first step is in the column, not below ({w})"
            );
        }
        let full = first_step(false, 100);
        let hint_w = line_width(&full[1]);
        let w = hint_w + 1;
        assert!(w < WIDE_COLS);
        let narrow = nerd(w);
        assert!(!narrow.parts[1].rows.is_empty(), "below the spider");
        let hints_below = text(&narrow.parts[1].rows[1]);
        assert!(
            !hints_below.contains("alt+\\ panel"),
            "one column less than the hints: the last hint goes: {hints_below:?}"
        );
        let roomy = nerd(hint_w + 2);
        assert_eq!(
            line_width(&roomy.parts[1].rows[1]),
            hint_w,
            "one column more: all hints"
        );
    }

    #[test]
    fn a_low_screen_stacks_only_sections_that_fit_with_the_blank_row() {
        let d = data_with(2, 3);
        for height in 12usize..=60 {
            let laid = low_layout(
                80,
                height,
                &Sections {
                    data: &d,
                    tier: GlyphTier::Nerd,
                },
            );
            let room = height.saturating_sub(laid.parts[1].rows.len());
            assert!(
                laid.parts[0].rows.len() <= room,
                "height {height}: {} rows for room {room}",
                laid.parts[0].rows.len()
            );
        }
    }

    #[test]
    fn a_layout_at_96_columns_is_the_wide_one_and_uses_its_width_less_edge() {
        let mut d = data_with(1, 0);
        d.info.model = Some("m".repeat(100));
        let paint = Paint {
            depth: None,
            light: false,
        };
        let all = Fit {
            graph: true,
            details: true,
        };
        let wide = layout_with(WIDE_COLS, &d, GlyphTier::Nerd, paint, all);
        assert_eq!(
            wide.parts[0].x,
            ART_COLS + GAP,
            "at 96 columns the sections stand beside the spider"
        );
        let narrow = layout_with(WIDE_COLS - 1, &d, GlyphTier::Nerd, paint, all);
        assert_eq!(narrow.parts[0].x, ART_COLS + 2, "at 95 they do not");
        let width = 70;
        let laid = layout_with(width, &d, GlyphTier::Nerd, paint, all);
        let edge = ART_COLS + 2 + EDGE;
        let max = laid.parts[0].rows.iter().map(|r| line_width(r)).max().unwrap_or(0);
        assert_eq!(
            max,
            width - edge,
            "the side column ends one edge column before the screen edge"
        );
    }

    #[test]
    fn the_model_stays_on_the_version_row_only_when_the_three_fit() {
        let info = WelcomeInfo {
            version: "1".into(),
            model: Some("abcd".into()),
            extensions: 0,
            context_files: 0,
        };
        // "v1" (2) + the dot (1) + "abcd" (4) = 7 columns; at 6 the version goes to the facts row.
        let rows = text_block(&info, "", false, 6, 0);
        let head = text(&rows[2]);
        assert!(
            !head.contains("v1") && head.contains("abcd"),
            "split at one column too few: {head:?}"
        );
        assert!(
            rows.iter().any(|r| text(r).contains("v1")),
            "the version moved to another row"
        );
        let rows = text_block(&info, "", false, 7, 0);
        let head = text(&rows[2]);
        assert!(head.contains("v1") && head.contains("abcd"), "together at 7: {head:?}");
    }

    #[test]
    fn a_hint_is_kept_whole_when_it_exactly_fills_the_room() {
        let sep = format!(" {DOT} ");
        let two = "/ commands".width() + sep.width() + "/hotkeys".width();
        let line = hints(&sep, false, two);
        let got = text(&line);
        assert!(got.contains("/hotkeys"), "exactly the room: {got:?}");
        assert_eq!(line_width(&line), two);
        let short = text(&hints(&sep, false, two - 1));
        assert!(!short.contains("/hotkeys"), "one column less: {short:?}");
    }

    #[test]
    fn grouped_puts_commas_between_thousands_only() {
        for (n, s) in [
            (0u64, "0"),
            (1, "1"),
            (12, "12"),
            (123, "123"),
            (999, "999"),
            (1000, "1,000"),
            (12_345, "12,345"),
            (123_456, "123,456"),
            (1_234_567, "1,234,567"),
        ] {
            assert_eq!(grouped(n), s, "{n}");
        }
    }

    #[test]
    fn the_activity_note_needs_the_room_of_the_heading_and_its_margins() {
        let a = act(&[1]);
        let paint = Paint {
            depth: None,
            light: false,
        };
        let narrow = activity_rows(Some(&a), 27, GlyphTier::Ascii, paint);
        let joined = lines_text(&narrow).join("\n");
        assert!(!joined.contains("answers a day"), "no note in 12 columns: {joined}");
        let wide = activity_rows(Some(&a), 37, GlyphTier::Ascii, paint);
        assert!(
            lines_text(&wide).join("\n").contains("answers a day"),
            "22 columns hold the shortest note"
        );
    }

    #[test]
    fn the_totals_show_a_streak_from_two_and_keep_a_fact_that_exactly_fits() {
        let paint = Paint {
            depth: None,
            light: false,
        };
        let one = lines_text(&activity_rows(Some(&act(&[1])), 80, GlyphTier::Ascii, paint)).join("\n");
        assert!(one.contains("1 active day"), "{one}");
        assert!(!one.contains("in a row"), "a streak of one is no streak: {one}");
        let two = lines_text(&activity_rows(Some(&act(&[1, 2])), 80, GlyphTier::Ascii, paint)).join("\n");
        assert!(two.contains("2 in a row"), "{two}");
        // "1 active day" (12) + " · 1 session" (12) in exactly 24 columns keeps the session.
        let narrow = activity_rows(Some(&act(&[1])), 24, GlyphTier::Ascii, paint);
        let row = lines_text(&narrow)
            .into_iter()
            .find(|r| r.contains("active day"))
            .expect("totals row");
        assert!(
            row.contains("1 session"),
            "the fact that exactly fills the width stays: {row:?}"
        );
    }

    #[test]
    fn wrapped_breaks_between_words_at_the_column() {
        let got = |text: &str, w: usize| -> Vec<String> { wrapped(text, w).into_iter().collect() };
        assert_eq!(got("a bb cc", 4), vec!["a bb".to_owned(), "cc".to_owned()]);
        assert_eq!(got("a bb", 4), vec!["a bb".to_owned()]);
        assert_eq!(got("a bb", 5), vec!["a bb".to_owned()]);
        assert_eq!(got("a bb", 3), vec!["a".to_owned(), "bb".to_owned()]);
        assert_eq!(got("a", 1), vec!["a".to_owned()]);
        assert_eq!(got("a b c d", 3), vec!["a b".to_owned(), "c d".to_owned()]);
    }

    #[test]
    fn quotas_fit_only_when_the_stacked_figures_fit() {
        let mut p = provider("P", Access::Key);
        p.slots[0] = Some(slot(42.0, false, None));
        let u = WelcomeUsage {
            fetched_at_ms: None,
            providers: vec![p],
        };
        let need = table_width(WINDOWS[5], 0, 1);
        assert!(quotas_fit(&u, need), "exactly");
        assert!(!quotas_fit(&u, need - 1), "one column less");
    }

    /// `Anthropic` with two windows, `OpenCode` Go with three, `Antigravity` with a text, and three without limits.
    fn table(broken: bool) -> WelcomeUsage {
        let mut a = provider("Anthropic", Access::SignedIn);
        a.slots = [
            Some(slot(7.0, false, Some(NOW + 3 * 3_600_000))),
            Some(slot(30.0, false, Some(NOW + 5 * 86_400_000))),
            None,
        ];
        if broken {
            a.access = Access::Expired;
        }
        let mut b = provider("OpenCode Go", Access::Key);
        b.slots = [
            Some(slot(0.0, false, Some(NOW + 4 * 3_600_000))),
            Some(slot(85.0, false, Some(NOW + 3 * 86_400_000))),
            Some(slot(42.0, false, Some(NOW + 28 * 86_400_000))),
        ];
        let mut c = provider("Antigravity", Access::SignedIn);
        c.note = Some("Gemini 0% used, other models 0% used".into());
        let others = ["Anthropic API", "llama-swap", "opencode"].map(|l| provider(l, Access::Key));
        WelcomeUsage {
            fetched_at_ms: Some(NOW - 60_000),
            providers: [vec![a, b, c], others.to_vec()].concat(),
        }
    }

    #[test]
    fn the_usage_table_names_the_windows_once() {
        let got: Vec<String> = lines_text(&provider_rows(&table(false), 80, NOW))
            .iter()
            .map(|line| line.trim_end().to_owned())
            .collect();
        assert!(
            got[0].starts_with("─ Usage ─") && got[0].ends_with("─ updated 1m ago"),
            "{got:?}"
        );
        assert_eq!(got[1], "             5 hours             week                month");
        assert_eq!(got[2], "Anthropic    ▄▄▄▄▄▄▄▄   7% 3h    ▄▄▄▄▄▄▄▄  30% 5d");
        assert_eq!(
            got[3],
            "OpenCode Go  ▄▄▄▄▄▄▄▄   0% 4h    ▄▄▄▄▄▄▄▄  85% 3d    ▄▄▄▄▄▄▄▄  42% 28d"
        );
        assert_eq!(got[4], "Antigravity  Gemini 0% used, other models 0% used");
        assert_eq!(got[5], "Also ready: Anthropic API, llama-swap, opencode");
        assert_eq!(got[6], "figures: share used and time to the reset");
        assert_eq!(got.len(), 7);
    }

    #[test]
    fn a_narrow_usage_table_drops_bars_then_stacks_and_keeps_every_figure() {
        for w in 33..=80 {
            let got = lines_text(&provider_rows(&table(false), w, NOW));
            let all = got.join("\n");
            for figure in ["7% 3h", "30% 5d", "0% 4h", "85% 3d", "42% 28d"] {
                assert!(all.contains(figure), "{figure} lost at {w}:\n{all}");
            }
            let words: Vec<&str> = all.split_whitespace().collect();
            let words = words.join(" ");
            assert!(words.contains("other models 0% used"), "text cut at {w}:\n{all}");
            assert!(
                words.contains("Anthropic API, llama-swap, opencode"),
                "names cut at {w}:\n{all}"
            );
            assert!(got.iter().all(|line| line.width() <= w), "over {w}:\n{all}");
        }
    }

    #[test]
    fn a_signed_out_provider_says_so_at_every_width() {
        for w in 20..=80 {
            let all = lines_text(&provider_rows(&table(true), w, NOW)).join(" ");
            let words = all.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                words.contains("Anthropic signed out: sign in again with /login"),
                "at {w}: {words}"
            );
        }
    }

    #[test]
    fn the_age_is_shortened_then_left_out() {
        let at = |w| text(&usage_rule(w, Some(NOW - 3_600_000), NOW));
        assert!(at(40).ends_with(" updated 1h ago"), "{}", at(40));
        assert!(at(18).ends_with(" 1h ago") && !at(18).contains("updated"), "{}", at(18));
        assert!(!at(12).contains("ago"), "{}", at(12));
    }

    fn pct_line(pct: f64, limited: bool, style: Windows, resets_at_ms: Option<u64>) -> Line {
        let mut p = provider("P", Access::Key);
        p.slots[0] = Some(slot(pct, limited, resets_at_ms));
        windows_line(&p, style, &[0], NOW)
    }

    fn pct_token(pct: f64, limited: bool) -> Token {
        let line = pct_line(pct, limited, WINDOWS[6], None);
        line.iter()
            .find_map(|s| match (&s.ink, s.text.contains('%')) {
                (Ink::Theme(t), true) => Some(*t),
                _ => None,
            })
            .expect("the share")
    }

    #[test]
    fn the_window_colour_follows_the_share_and_the_limit() {
        assert_eq!(pct_token(90.0, false), Token::Error);
        assert_eq!(pct_token(89.9, false), Token::Warning);
        assert_eq!(pct_token(70.0, false), Token::Warning);
        assert_eq!(pct_token(69.9, false), Token::Accent);
        assert_eq!(
            pct_token(10.0, true),
            Token::Error,
            "a limited window is red at any share"
        );
        assert_eq!(pct_token(10.0, false), Token::Accent);
    }

    fn bar_counts(pct: f64, style: Windows) -> (usize, usize) {
        let line = pct_line(pct, false, style, None);
        let mut filled = 0;
        let mut empty = 0;
        for s in &line {
            if s.text.is_empty() || !s.text.chars().all(|c| c == '▄') {
                continue;
            }
            match s.ink {
                Ink::Theme(_) => filled += s.text.chars().count(),
                Ink::Level(0) => empty += s.text.chars().count(),
                Ink::Level(_) => {}
            }
        }
        (filled, empty)
    }

    #[test]
    fn the_bar_thins_out_zero_and_full_and_clamps_the_other_shares() {
        let style = windows(false, 8, false, 2);
        assert_eq!(bar_counts(0.0, style), (0, 8), "nothing used: no filled cell");
        assert_eq!(bar_counts(100.0, style), (8, 0), "full: every cell filled");
        assert_eq!(bar_counts(50.0, style), (4, 4), "half");
        assert_eq!(bar_counts(94.0, style), (7, 1), "never quite full");
    }

    #[test]
    fn a_style_without_the_reset_time_does_not_add_it() {
        let line = pct_line(42.0, false, WINDOWS[6], Some(NOW + 3_600_000));
        let got = text(&line);
        assert!(!got.contains("1h"), "no reset time in a style without it: {got:?}");
        let with = pct_line(42.0, false, WINDOWS[0], Some(NOW + 3_600_000));
        assert!(text(&with).contains("1h"), "a style with the time shows it");
    }

    #[test]
    fn the_bars_stay_long_while_the_table_fits_in_70_columns() {
        let row = lines_text(&provider_rows(&table(false), 70, NOW))
            .into_iter()
            .find(|l| l.starts_with("OpenCode Go"))
            .expect("the OpenCode row");
        assert!(row.contains("▄▄▄▄▄▄▄▄   0% 4h"), "{row:?}");
    }

    #[test]
    fn a_note_stays_on_its_provider_line_when_it_fits_in_49_columns() {
        let got = lines_text(&provider_rows(&table(false), 49, NOW));
        assert!(
            got.contains(&"Antigravity  Gemini 0% used, other models 0% used".to_owned()),
            "{got:?}"
        );
    }

    #[test]
    fn the_windows_stay_beside_the_name_while_they_fit_in_41_columns() {
        let got = lines_text(&provider_rows(&table(false), 41, NOW));
        let row = got
            .iter()
            .find(|l| l.starts_with("Anthropic"))
            .expect("the Anthropic row");
        assert!(row.contains("7% 3h"), "{got:?}");
    }

    #[test]
    fn the_also_ready_names_fill_a_line_that_exactly_fits() {
        let (a, b) = (provider("a", Access::Key), provider("b", Access::Key));
        let rows = ready_rows(&[&a, &b], true, 16);
        assert_eq!(lines_text(&rows), vec!["Also ready: a, b".to_owned()]);
    }

    #[test]
    fn a_long_also_ready_name_is_cut_to_its_line() {
        let (a, b) = (
            provider("Anthropic API key provider", Access::Key),
            provider("b", Access::Key),
        );
        let rows = ready_rows(&[&a, &b], true, 20);
        for row in &rows {
            assert!(line_width(row) <= 20, "{:?}", lines_text(&rows));
        }
    }
}
