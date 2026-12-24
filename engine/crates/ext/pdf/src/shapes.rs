//! The shapes button's menu: what a drag on the page draws, with its colour, width and fill. It opens under the button, works by
//! mouse and by keys, and the button shows the shape used last. Plain text only, in the glyphs of each tier.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use spidair_pdf::annot::{Shape, cross, dragged_box, snapped, tick};
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_tui::theme::{Theme, Token};
use unicode_width::UnicodeWidthStr;

use crate::ink::{Colour, DEFAULT_COLOURS, Pen};

/// The side of a tick or a cross that is clicked, not dragged, in points.
const MARK_SIDE: f32 = 14.0;
/// The menu's width in cells, its border included.
pub const MENU_WIDTH: u16 = 32;
/// The narrowest menu whose rows are whole.
const MENU_NARROW: u16 = 22;
/// The menu's rows when everything fits: the tools, a rule, the colour, width and fill rows, and the border.
const FULL_ROWS: u16 = 7 + 1 + 4 + 2;

/// What a drag draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tool {
    /// A rectangle; a square with Shift.
    #[default]
    Rectangle,
    /// An ellipse; a circle with Shift.
    Ellipse,
    /// A straight line.
    Line,
    /// A line with an arrow head at its end.
    Arrow,
    /// Text typed on the page.
    Text,
    /// A tick.
    Tick,
    /// A cross.
    Cross,
}

impl Tool {
    /// The tools in menu order.
    pub const ALL: [Self; 7] = [
        Self::Rectangle,
        Self::Ellipse,
        Self::Line,
        Self::Arrow,
        Self::Text,
        Self::Tick,
        Self::Cross,
    ];

    /// The name in the menu.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Rectangle => "Rectangle",
            Self::Ellipse => "Ellipse",
            Self::Line => "Line",
            Self::Arrow => "Arrow",
            Self::Text => "Text box",
            Self::Tick => "Tick",
            Self::Cross => "Cross",
        }
    }

    /// The key that picks it while the menu is open.
    #[must_use]
    pub fn key(self) -> char {
        match self {
            Self::Rectangle => 'r',
            Self::Ellipse => 'e',
            Self::Line => 'l',
            Self::Arrow => 'a',
            Self::Text => 't',
            Self::Tick => 'v',
            Self::Cross => 'x',
        }
    }

    /// Its icon: one cell in the nerd tier, up to two in the others.
    #[must_use]
    pub fn icon(self, tier: IconMode) -> &'static str {
        match (tier, self) {
            (IconMode::Nerd, Self::Rectangle) => "\u{f0e5f}",
            (IconMode::Nerd, Self::Ellipse) => "\u{f0ea1}",
            (IconMode::Nerd, Self::Line) => "\u{f0fdf}",
            (IconMode::Nerd, Self::Arrow) => "\u{f005c}",
            (IconMode::Nerd, Self::Text) => "\u{f0284}",
            (IconMode::Nerd, Self::Tick) => "\u{f012c}",
            (IconMode::Nerd, Self::Cross) => "\u{f0156}",
            (IconMode::Unicode, Self::Line) => "╱",
            (IconMode::Unicode, Self::Arrow) => "→",
            (IconMode::Unicode, Self::Cross) => "╳",
            (_, Self::Rectangle) => "[]",
            (_, Self::Ellipse) => "()",
            (_, Self::Line) => "/",
            (_, Self::Arrow) => "->",
            (_, Self::Text) => "T",
            (_, Self::Tick) => "v",
            (_, Self::Cross) => "x",
        }
    }

    /// Whether Shift (or the menu's square switch) changes what a drag draws.
    #[must_use]
    pub fn has_regular(self) -> bool {
        matches!(self, Self::Rectangle | Self::Ellipse | Self::Line | Self::Arrow)
    }

    /// The shape a drag from `from` to `to` draws. A tick, a cross or a text box also comes from a click; `None` for a click with
    /// one of the others, and for a text box, which is typed.
    #[must_use]
    pub fn shape(self, from: [f32; 2], to: [f32; 2], regular: bool) -> Option<Shape> {
        let clicked = (to[0] - from[0]).hypot(to[1] - from[1]) < 2.0;
        let line_end = if regular { snapped(from, to) } else { to };
        let mark_box = if clicked {
            let half = MARK_SIDE / 2.0;
            [from[0] - half, from[1] - half, from[0] + half, from[1] + half]
        } else {
            dragged_box(from, to, regular)
        };
        match self {
            Self::Tick => Some(Shape::Ink {
                strokes: tick(mark_box),
            }),
            Self::Cross => Some(Shape::Ink {
                strokes: cross(mark_box),
            }),
            _ if clicked => None,
            Self::Rectangle => Some(Shape::Rect { rect: mark_box }),
            Self::Ellipse => Some(Shape::Ellipse { rect: mark_box }),
            Self::Line | Self::Arrow => Some(Shape::Line {
                from,
                to: line_end,
                arrow: self == Self::Arrow,
            }),
            Self::Text => None,
        }
    }
}

/// What a click or a key in the menu does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    /// Draw this from now on. The menu closes.
    Tool(Tool),
    /// The default colour with this index.
    Colour(usize),
    /// The line wider or thinner by this many pixels.
    Width(i32),
    /// Filled or not.
    Fill,
    /// Squares, circles and straight angles without Shift, or not.
    Regular,
    /// Nothing: the press was on the menu's frame.
    Nothing,
}

/// The shapes button's state: the tool, how it draws, and the open menu.
#[derive(Debug, Clone, Default)]
pub struct Shapes {
    /// The tool used last: the button shows it.
    pub tool: Tool,
    /// Whether rectangles and ellipses are filled.
    pub filled: bool,
    /// Squares, circles and straight angles without holding Shift: for a terminal that keeps Shift for itself.
    pub regular: bool,
    /// The row the keys are on while the menu is open.
    open: Option<usize>,
    /// Where the last draw put what a click picks.
    hits: Vec<(Rect, Pick)>,
}

impl Shapes {
    /// Whether the menu is open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Opens the menu on the tool used last, or closes it.
    pub fn toggle(&mut self) {
        self.open = match self.open {
            Some(_) => None,
            None => Tool::ALL.iter().position(|t| *t == self.tool),
        };
    }

    /// Closes the menu.
    pub fn close(&mut self) {
        self.open = None;
        self.hits.clear();
    }

    /// Moves the row the keys are on.
    pub fn step(&mut self, down: bool) {
        if let Some(row) = self.open.as_mut() {
            let count = Tool::ALL.len();
            *row = (*row + if down { 1 } else { count - 1 }) % count;
        }
    }

    /// The tool of the row the keys are on.
    #[must_use]
    pub fn at_cursor(&self) -> Option<Tool> {
        Tool::ALL.get(self.open?).copied()
    }

    /// What the key `c` does while the menu is open.
    #[must_use]
    pub fn pick_key(c: char) -> Option<Pick> {
        if let Some(tool) = Tool::ALL.into_iter().find(|t| t.key() == c.to_ascii_lowercase()) {
            return Some(Pick::Tool(tool));
        }
        match c {
            'f' => Some(Pick::Fill),
            's' => Some(Pick::Regular),
            '+' | '=' => Some(Pick::Width(1)),
            '-' => Some(Pick::Width(-1)),
            '1'..='8' => Some(Pick::Colour(c.to_digit(10).and_then(|d| usize::try_from(d).ok())? - 1)),
            _ => None,
        }
    }

    /// What a click on the cell picks: `None` outside the menu.
    #[must_use]
    pub fn pick_at(&self, column: u16, row: u16) -> Option<Pick> {
        let inside = |area: &Rect| area.contains((column, row).into());
        self.hits.iter().find(|(area, _)| inside(area)).map(|(_, pick)| *pick)
    }

    /// The cells the open menu covers, under the button at `button` and inside `page`. `None` when it is closed or there is no
    /// room for the tools.
    #[must_use]
    pub fn menu_area(&self, button: Rect, page: Rect) -> Option<Rect> {
        self.open?;
        let tools = u16::try_from(Tool::ALL.len()).unwrap_or(0) + 2;
        let height = if page.height >= FULL_ROWS { FULL_ROWS } else { tools };
        let width = MENU_WIDTH.min(page.width);
        if page.height < tools || width < MENU_NARROW {
            return None;
        }
        // Under the button; moved left when it would leave the page area.
        let x = button.x.min(page.right() - width).max(page.x);
        Some(Rect::new(x, page.y, width, height))
    }

    /// Draws the open menu into `area` (see [`Shapes::menu_area`]) and remembers what is where, for clicks.
    pub fn draw_menu(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, tier: IconMode, pen: &Pen) {
        self.hits.clear();
        let Some(cursor) = self.open else {
            return;
        };
        let mut menu = Menu {
            area,
            buf,
            theme,
            tier,
            hits: Vec::new(),
        };
        menu.frame();
        let mut y = area.y + 1;
        for (row, tool) in Tool::ALL.into_iter().enumerate() {
            menu.tool(y, tool, row == cursor, tool == self.tool);
            y += 1;
        }
        if area.height >= FULL_ROWS {
            menu.rule(y);
            menu.colours(y + 1, pen);
            menu.width(y + 2, pen);
            menu.switch(y + 3, "Filled", self.filled, 'f', Pick::Fill);
            let regular = if menu.roomy() {
                "Square, circle (shift)"
            } else {
                "Square"
            };
            menu.switch(y + 4, regular, self.regular, 's', Pick::Regular);
        }
        self.hits = menu.hits;
        self.hits.push((area, Pick::Nothing));
    }
}

/// The menu while it is drawn.
struct Menu<'a> {
    area: Rect,
    buf: &'a mut Buffer,
    theme: &'a Theme,
    tier: IconMode,
    hits: Vec<(Rect, Pick)>,
}

impl Menu<'_> {
    /// The frame's characters: corners (top left, top right, bottom left, bottom right), the lines, and the rule's ends.
    fn lines(&self) -> [&'static str; 8] {
        match self.tier {
            IconMode::Ascii => ["+", "+", "+", "+", "-", "|", "+", "+"],
            IconMode::Unicode | IconMode::Nerd => ["╭", "╮", "╰", "╯", "─", "│", "├", "┤"],
        }
    }

    fn put(&mut self, x: u16, y: u16, text: &str, style: Style) -> u16 {
        let room = usize::from((self.area.right() - 1).saturating_sub(x));
        self.buf.set_stringn(x, y, text, room, style).0
    }

    fn frame(&mut self) {
        let area = self.area;
        let [top_left, top_right, bottom_left, bottom_right, across, down, ..] = self.lines();
        let border = self.theme.fg(Token::BorderAccent);
        let blank = " ".repeat(usize::from(area.width));
        let line = across.repeat(usize::from(area.width - 2));
        for y in area.y..area.bottom() {
            self.buf.set_string(area.x, y, &blank, Style::reset());
            self.buf.set_string(area.x, y, down, border);
            self.buf.set_string(area.right() - 1, y, down, border);
        }
        self.buf
            .set_string(area.x, area.y, format!("{top_left}{line}{top_right}"), border);
        self.buf.set_string(
            area.x,
            area.bottom() - 1,
            format!("{bottom_left}{line}{bottom_right}"),
            border,
        );
        self.put(area.x + 2, area.y, " Shapes ", self.theme.fg(Token::Text));
    }

    fn rule(&mut self, y: u16) {
        let [.., across, _, left, right] = self.lines();
        let line = across.repeat(usize::from(self.area.width - 2));
        let text = format!("{left}{line}{right}");
        self.buf
            .set_string(self.area.x, y, text, self.theme.fg(Token::BorderAccent));
    }

    /// A row's cells inside the frame.
    fn row(&self, y: u16) -> Rect {
        Rect::new(self.area.x + 1, y, self.area.width - 2, 1)
    }

    /// The key of a row, at its right end.
    fn key(&mut self, y: u16, key: &str, style: Style) {
        let width = u16::try_from(UnicodeWidthStr::width(key)).unwrap_or(0);
        self.buf.set_string(self.area.right() - 2 - width, y, key, style);
    }

    fn tool(&mut self, y: u16, tool: Tool, at_cursor: bool, chosen: bool) {
        let row = self.row(y);
        let (base, dim) = if at_cursor {
            let filled = self.theme.fg(Token::Text).patch(self.theme.bg(Token::SelectedBg));
            self.buf.set_style(row, filled);
            (filled, filled)
        } else {
            (self.theme.fg(Token::Text), self.theme.fg(Token::Dim))
        };
        let base = if chosen {
            base.add_modifier(Modifier::BOLD)
        } else {
            base
        };
        self.put(row.x + 1, y, tool.icon(self.tier), base);
        self.put(row.x + 4, y, tool.name(), base);
        self.key(y, &tool.key().to_string(), dim);
        self.hits.push((row, Pick::Tool(tool)));
    }

    /// Whether the menu has its full width: in a narrow column the swatches are one cell and the names shorter.
    fn roomy(&self) -> bool {
        self.area.width >= MENU_WIDTH
    }

    fn colours(&mut self, y: u16, pen: &Pen) {
        let row = self.row(y);
        self.put(row.x + 1, y, "Colour", self.theme.fg(Token::Text));
        let (swatch, picked) = match (self.tier, self.roomy()) {
            (IconMode::Ascii, true) => ("##", "[]"),
            (IconMode::Ascii, false) => ("#", "*"),
            (_, true) => ("██", "[]"),
            (_, false) => ("█", "*"),
        };
        let side = u16::try_from(swatch.chars().count()).unwrap_or(1);
        let mut x = row.x + if self.roomy() { 9 } else { 8 };
        for (i, [r, g, b]) in DEFAULT_COLOURS.into_iter().enumerate() {
            let chosen = pen.colour == Colour::Default(i);
            let colour = Style::default().fg(Color::Rgb(r, g, b));
            let (shown, style) = if chosen {
                (picked, colour.add_modifier(Modifier::BOLD))
            } else {
                (swatch, colour)
            };
            self.put(x, y, shown, style);
            self.hits.push((Rect::new(x, y, side, 1), Pick::Colour(i)));
            x += side;
        }
        self.key(y, "1-8", self.theme.fg(Token::Dim));
    }

    fn width(&mut self, y: u16, pen: &Pen) {
        let row = self.row(y);
        let (text, dim) = (self.theme.fg(Token::Text), self.theme.fg(Token::Dim));
        self.put(row.x + 1, y, "Width", text);
        let (less, value, more) = if self.roomy() {
            (row.x + 9, row.x + 13, row.x + 19)
        } else {
            (row.x + 8, row.x + 12, row.x + 17)
        };
        self.put(less, y, "[-]", text);
        self.put(value, y, &format!("{} px", pen.width_px), text);
        self.put(more, y, "[+]", text);
        if self.roomy() {
            self.key(y, "+ -", dim);
        }
        self.hits.push((Rect::new(less, y, 3, 1), Pick::Width(-1)));
        self.hits.push((Rect::new(more, y, 3, 1), Pick::Width(1)));
    }

    fn switch(&mut self, y: u16, name: &str, on: bool, key: char, pick: Pick) {
        let row = self.row(y);
        let text = self.theme.fg(Token::Text);
        self.put(row.x + 1, y, if on { "[x]" } else { "[ ]" }, text);
        self.put(row.x + 5, y, name, text);
        self.key(y, &key.to_string(), self.theme.fg(Token::Dim));
        self.hits.push((row, pick));
    }
}
