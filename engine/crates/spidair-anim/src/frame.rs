// Vendored from cellophane (https://github.com/km-clay/cellophane, MIT, see LICENSE-cellophane),
// commit 2f4b62cb9729f021f3489b11b77b4e482eaaa88d, src/frame.rs.
// Changes: colors are ratatui `Color`s (no crossterm); `Grapheme` is std-only (no SmallVec: one char inline,
// longer clusters boxed) and measures width per cluster; `CellFlags` is a std bit set (no bitflags);
// `Frame::from_terminal`/`from_command` and the crossterm `Display` for `Cell` are dropped;
// `Cell::style`, `Frame::from_rect` and `Frame::to_lines` (ratatui text output) are added.

use std::fmt::{self, Display};
use std::ops::{BitOr, BitOrAssign};

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// A rectangular grid of [`Cell`]s: one frame of terminal output. All rows have equal length.
#[derive(Default, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Frame(Vec<Vec<Cell>>);

impl Frame {
    /// Take the contents, leaving a blank grid of the same size.
    #[must_use]
    pub fn take(&mut self) -> Self {
        let blank = Self::with_capacity(self.width(), self.height());
        std::mem::replace(self, blank)
    }
    /// Number of rows.
    pub fn height(&self) -> usize {
        self.0.len()
    }
    /// Number of columns.
    pub fn width(&self) -> usize {
        self.0.first().map_or(0, Vec::len)
    }
    /// Consume the frame and return the cell grid.
    pub fn into_cells(self) -> Vec<Vec<Cell>> {
        self.0
    }
    /// Borrow the cell grid.
    pub fn cells(&self) -> &[Vec<Cell>] {
        &self.0
    }
    pub(crate) fn push_row(&mut self, cols: usize) {
        self.0.push(vec![Cell::default(); cols]);
    }
    /// The cell at `row`, `col`, or `None` when out of bounds.
    pub fn get_cell(&self, row: usize, col: usize) -> Option<&Cell> {
        self.0.get(row).and_then(|r| r.get(col))
    }
    /// The cell at `row`, `col` for writing, or `None` when out of bounds.
    pub fn get_cell_mut(&mut self, row: usize, col: usize) -> Option<&mut Cell> {
        self.0.get_mut(row).and_then(|r| r.get_mut(col))
    }
    /// A blank frame of `cols` x `rows` default cells.
    pub fn with_capacity(cols: usize, rows: usize) -> Self {
        Self(vec![vec![Cell::default(); cols]; rows])
    }
    /// A blank frame the size of a ratatui `Rect`.
    pub fn from_rect(rect: Rect) -> Self {
        Self::with_capacity(rect.width.into(), rect.height.into())
    }
    /// A frame from a prebuilt grid. Panics if the rows differ in length.
    pub fn from_cells(cells: Vec<Vec<Cell>>) -> Self {
        if let Some(len) = cells.first().map(Vec::len) {
            assert!(
                cells.iter().all(|row| row.len() == len),
                "all rows in a Frame must have equal length"
            );
        }
        Self(cells)
    }
    /// `(rows, cols)`, or `None` for an empty frame.
    pub fn dims(&self) -> Option<(usize, usize)> {
        (!self.0.is_empty()).then(|| (self.height(), self.width()))
    }
    /// Resize to `w` x `h`; new cells are blank, extra cells are cut.
    pub fn resize(&mut self, w: usize, h: usize) {
        for row in &mut self.0 {
            row.resize(w, Cell::default());
        }
        self.0.resize(h, vec![Cell::default(); w]);
    }
    /// Write `text` into row `row` from column `col` with `style`, one grapheme per cell (wide graphemes mark the
    /// next cell as continuation). Stops at the right edge. Returns the column after the text.
    pub fn put_str(&mut self, row: usize, mut col: usize, text: &str, style: Style) -> usize {
        for g in text.graphemes(true) {
            let width = g.width();
            if col + width.max(1) > self.width() {
                break;
            }
            if let Some(cell) = self.get_cell_mut(row, col) {
                *cell = Cell::from(Grapheme::from(g)).with_style(style);
            }
            if width > 1
                && let Some(next) = self.get_cell_mut(row, col + 1)
            {
                *next = Cell::default().with_flags(CellFlags::WIDE_CONTINUATION);
            }
            col += width;
        }
        col
    }
    /// The frame as ratatui lines: runs of equal style become one span, continuation cells are skipped and
    /// trailing blank default cells are trimmed. This is how ANSI-colored tool output reaches ratatui widgets.
    pub fn to_lines(&self) -> Vec<Line<'static>> {
        self.0.iter().map(|row| row_to_line(row)).collect()
    }
}

fn row_to_line(row: &[Cell]) -> Line<'static> {
    let end = row.iter().rposition(|c| *c != Cell::default()).map_or(0, |i| i + 1);
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut text = String::new();
    let mut style = None;
    for cell in row[..end]
        .iter()
        .filter(|c| !c.flags.contains(CellFlags::WIDE_CONTINUATION))
    {
        let s = cell.style();
        if style.is_some_and(|cur| cur != s) {
            spans.push(Span::styled(std::mem::take(&mut text), style.unwrap_or_default()));
        }
        style = Some(s);
        text.push_str(cell.ch.as_str(&mut [0; 4]));
    }
    if let Some(s) = style {
        spans.push(Span::styled(text, s));
    }
    Line::from(spans)
}

/// A unicode grapheme cluster. A single char is stored inline; longer clusters (ZWJ emoji, combining marks)
/// are boxed.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Grapheme(Repr);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Repr {
    Char(char),
    Str(Box<str>),
}

impl Grapheme {
    /// The chars of the cluster.
    pub fn chars(&self) -> impl Iterator<Item = char> + '_ {
        let (one, many) = match &self.0 {
            Repr::Char(c) => (Some(*c), ""),
            Repr::Str(s) => (None, &**s),
        };
        one.into_iter().chain(many.chars())
    }
    /// The cluster as `&str`; `buf` holds the encoding of a single char.
    pub fn as_str<'a>(&'a self, buf: &'a mut [u8; 4]) -> &'a str {
        match &self.0 {
            Repr::Char(c) => c.encode_utf8(buf),
            Repr::Str(s) => s,
        }
    }
    /// Display width in columns (unprintable chars count 0).
    pub fn width(&self) -> usize {
        match &self.0 {
            Repr::Char(c) => c.width().unwrap_or(0),
            Repr::Str(s) => s.width(),
        }
    }
    /// `true` for a single `'\n'`.
    pub fn is_lf(&self) -> bool {
        self.is_char('\n')
    }
    /// `true` when the cluster is exactly the char `c`.
    pub fn is_char(&self, c: char) -> bool {
        self.as_char() == Some(c)
    }
    /// The char, when the cluster is a single char.
    pub fn as_char(&self) -> Option<char> {
        match self.0 {
            Repr::Char(c) => Some(c),
            Repr::Str(_) => None,
        }
    }
    /// Append a codepoint (builds ZWJ sequences).
    pub fn push_char(&mut self, c: char) {
        let mut s = self.to_string();
        s.push(c);
        self.0 = Repr::Str(s.into_boxed_str());
    }
    /// `true` when every codepoint is whitespace.
    pub fn is_whitespace(&self) -> bool {
        self.chars().all(char::is_whitespace)
    }
}

impl From<char> for Grapheme {
    fn from(value: char) -> Self {
        Self(Repr::Char(value))
    }
}

impl From<&str> for Grapheme {
    /// One cluster from `value` (callers pass a single grapheme, e.g. from [`to_graphemes`]).
    fn from(value: &str) -> Self {
        let mut chars = value.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => Self(Repr::Char(c)),
            _ => Self(Repr::Str(value.into())),
        }
    }
}

impl Display for Grapheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str(&mut [0; 4]))
    }
}

/// Split `s` into user-perceived characters.
pub fn to_graphemes(s: &str) -> Vec<Grapheme> {
    s.graphemes(true).map(Grapheme::from).collect()
}

/// Text attributes of a [`Cell`] (the common ANSI SGR attributes) plus the wide-char continuation marker.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CellFlags(u16);

impl CellFlags {
    /// Bold (SGR 1).
    pub const BOLD: Self = Self(1);
    /// Italic (SGR 3).
    pub const ITALIC: Self = Self(1 << 1);
    /// Underline (SGR 4).
    pub const UNDERLINE: Self = Self(1 << 2);
    /// Reverse video (SGR 7).
    pub const INVERSE: Self = Self(1 << 3);
    /// Hidden (SGR 8).
    pub const HIDDEN: Self = Self(1 << 4);
    /// Strikethrough (SGR 9).
    pub const STRIKETHROUGH: Self = Self(1 << 5);
    /// Dim (SGR 2).
    pub const DIM: Self = Self(1 << 6);
    /// Slow blink (SGR 5).
    pub const BLINK: Self = Self(1 << 7);
    /// The cell is covered by the wide character to its left.
    pub const WIDE_CONTINUATION: Self = Self(1 << 8);
    const MODIFIERS: [(Self, Modifier); 8] = [
        (Self::BOLD, Modifier::BOLD),
        (Self::ITALIC, Modifier::ITALIC),
        (Self::UNDERLINE, Modifier::UNDERLINED),
        (Self::INVERSE, Modifier::REVERSED),
        (Self::HIDDEN, Modifier::HIDDEN),
        (Self::STRIKETHROUGH, Modifier::CROSSED_OUT),
        (Self::DIM, Modifier::DIM),
        (Self::BLINK, Modifier::SLOW_BLINK),
    ];

    /// No flags.
    pub const fn empty() -> Self {
        Self(0)
    }
    /// `true` when all flags of `other` are set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
    /// Both sets of flags.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    /// Set the flags of `other`.
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }
    /// Clear the flags of `other`.
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
    /// The ratatui modifiers for these flags.
    pub fn modifier(self) -> Modifier {
        Self::MODIFIERS
            .iter()
            .filter(|(f, _)| self.contains(*f))
            .fold(Modifier::empty(), |m, (_, x)| m | *x)
    }
    /// Flags from ratatui modifiers.
    pub fn from_modifier(m: Modifier) -> Self {
        Self::MODIFIERS
            .iter()
            .filter(|(_, x)| m.contains(*x))
            .fold(Self::empty(), |f, (x, _)| f | *x)
    }
}

impl BitOr for CellFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}

impl BitOrAssign for CellFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// One terminal cell: a grapheme, foreground/background colors and attributes. The default is a blank space
/// with reset colors.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cell {
    ch: Grapheme,
    fg: Color,
    bg: Color,
    flags: CellFlags,
}

impl Default for Cell {
    fn default() -> Self {
        Self::new(' ', Color::Reset, Color::Reset, CellFlags::empty())
    }
}

impl Cell {
    /// A cell with the given grapheme, colors and flags.
    pub fn new(ch: impl Into<Grapheme>, fg: Color, bg: Color, flags: CellFlags) -> Self {
        Self {
            ch: ch.into(),
            fg,
            bg,
            flags,
        }
    }
    /// The grapheme.
    pub fn ch(&self) -> &Grapheme {
        &self.ch
    }
    /// Foreground color.
    pub fn fg(&self) -> Color {
        self.fg
    }
    /// Background color.
    pub fn bg(&self) -> Color {
        self.bg
    }
    /// Attribute flags.
    pub fn flags(&self) -> CellFlags {
        self.flags
    }
    /// The ratatui style of the cell (colors and modifiers).
    pub fn style(&self) -> Style {
        Style::new().fg(self.fg).bg(self.bg).add_modifier(self.flags.modifier())
    }
    /// `true` when the cell shows nothing: whitespace on the default background.
    pub fn is_empty(&self) -> bool {
        self.ch.is_whitespace() && self.bg == Color::Reset
    }
    /// With background `bg`.
    #[must_use]
    pub fn with_bg(mut self, bg: Color) -> Self {
        self.bg = bg;
        self
    }
    /// With foreground `fg`.
    #[must_use]
    pub fn with_fg(mut self, fg: Color) -> Self {
        self.fg = fg;
        self
    }
    /// With flags `flags`.
    #[must_use]
    pub fn with_flags(mut self, flags: CellFlags) -> Self {
        self.flags = flags;
        self
    }
    /// With the colors and modifiers of a ratatui style (unset colors become `Reset`).
    #[must_use]
    pub fn with_style(mut self, style: Style) -> Self {
        self.fg = style.fg.unwrap_or(Color::Reset);
        self.bg = style.bg.unwrap_or(Color::Reset);
        self.flags = CellFlags::from_modifier(style.add_modifier);
        self
    }
    /// With char `ch`.
    #[must_use]
    pub fn with_char(mut self, ch: char) -> Self {
        self.ch = ch.into();
        self
    }
    /// Set the background.
    pub fn set_bg(&mut self, bg: Color) {
        self.bg = bg;
    }
    /// Set the foreground.
    pub fn set_fg(&mut self, fg: Color) {
        self.fg = fg;
    }
    /// Set the flags.
    pub fn set_flags(&mut self, flags: CellFlags) {
        self.flags = flags;
    }
    /// Set the char.
    pub fn set_char(&mut self, ch: char) {
        self.ch = ch.into();
    }
    /// Append a codepoint to the grapheme (ZWJ sequences).
    pub fn push_char(&mut self, ch: char) {
        self.ch.push_char(ch);
    }
}

impl From<char> for Cell {
    fn from(value: char) -> Self {
        Self::from(Grapheme::from(value))
    }
}

impl From<Grapheme> for Cell {
    fn from(value: Grapheme) -> Self {
        Self::new(value, Color::Reset, Color::Reset, CellFlags::empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grapheme_single_and_cluster() {
        let g = Grapheme::from('a');
        assert_eq!(
            (g.as_char(), g.width(), g.is_char('a'), g.is_lf()),
            (Some('a'), 1, true, false)
        );
        assert!(Grapheme::from('\n').is_lf());
        let family = "👩\u{200D}👧";
        let mut g = Grapheme::from("👩");
        g.push_char('\u{200D}');
        g.push_char('👧');
        assert_eq!(g, Grapheme::from(family));
        assert_eq!((g.as_char(), g.width(), g.to_string()), (None, 2, family.to_string()));
        assert_eq!(g.chars().count(), 3);
        assert!(Grapheme::from(" \t").is_whitespace());
        assert_eq!(Grapheme::from("x").as_char(), Some('x'));
        let gs = to_graphemes("e\u{301}中");
        assert_eq!(gs.len(), 2);
        assert_eq!(gs[0].width(), 1);
        assert_eq!(gs[1].width(), 2);
    }

    #[test]
    fn flags_and_modifiers_round_trip() {
        let mut f = CellFlags::BOLD | CellFlags::ITALIC;
        f |= CellFlags::UNDERLINE;
        assert!(f.contains(CellFlags::BOLD.union(CellFlags::UNDERLINE)));
        f.remove(CellFlags::BOLD);
        assert!(!f.contains(CellFlags::BOLD));
        assert_eq!(f.modifier(), Modifier::ITALIC | Modifier::UNDERLINED);
        let all = Modifier::all() - Modifier::RAPID_BLINK;
        assert_eq!(CellFlags::from_modifier(all).modifier(), all);
        assert_eq!(CellFlags::empty().modifier(), Modifier::empty());
    }

    #[test]
    fn cell_builders_and_setters() {
        let c = Cell::from('x')
            .with_fg(Color::Red)
            .with_bg(Color::Blue)
            .with_flags(CellFlags::BOLD)
            .with_char('y');
        assert_eq!(
            (c.ch().as_char(), c.fg(), c.bg(), c.flags()),
            (Some('y'), Color::Red, Color::Blue, CellFlags::BOLD)
        );
        assert_eq!(
            c.style(),
            Style::new().fg(Color::Red).bg(Color::Blue).add_modifier(Modifier::BOLD)
        );
        let mut d = Cell::default();
        assert!(d.is_empty());
        d.set_bg(Color::Green);
        assert!(!d.is_empty());
        d.set_fg(Color::Yellow);
        d.set_flags(CellFlags::DIM);
        d.set_char('z');
        d.push_char('\u{301}');
        assert_eq!(d.ch().to_string(), "z\u{301}");
        let s = Cell::default().with_style(Style::new().fg(Color::Cyan).add_modifier(Modifier::ITALIC));
        assert_eq!(
            (s.fg(), s.bg(), s.flags()),
            (Color::Cyan, Color::Reset, CellFlags::ITALIC)
        );
    }

    #[test]
    fn frame_dims_resize_take() {
        assert_eq!(Frame::default().dims(), None);
        let mut f = Frame::with_capacity(3, 2);
        assert_eq!(f.dims(), Some((2, 3)));
        *f.get_cell_mut(1, 2).unwrap() = Cell::from('q');
        assert_eq!(f.get_cell(1, 2).unwrap().ch().as_char(), Some('q'));
        assert!(f.get_cell(2, 0).is_none());
        f.resize(4, 3);
        assert_eq!((f.width(), f.height()), (4, 3));
        let taken = f.take();
        assert_eq!(taken.get_cell(1, 2).unwrap().ch().as_char(), Some('q'));
        assert_eq!(f, Frame::with_capacity(4, 3));
        assert_eq!(Frame::from_rect(Rect::new(5, 5, 7, 2)).dims(), Some((2, 7)));
        assert_eq!(Frame::from_cells(taken.clone().into_cells()), taken);
        assert_eq!(taken.cells().len(), 3);
    }

    #[test]
    #[should_panic(expected = "equal length")]
    fn from_cells_rejects_ragged_rows() {
        let _ = Frame::from_cells(vec![vec![Cell::default()], vec![]]);
    }

    #[test]
    fn put_str_handles_wide_and_clips() {
        let mut f = Frame::with_capacity(5, 1);
        let end = f.put_str(0, 0, "a中bc", Style::new().fg(Color::Red));
        assert_eq!(end, 5);
        assert!(f.get_cell(0, 2).unwrap().flags().contains(CellFlags::WIDE_CONTINUATION));
        assert_eq!(f.get_cell(0, 1).unwrap().fg(), Color::Red);
        let mut g = Frame::with_capacity(2, 1);
        assert_eq!(
            g.put_str(0, 1, "中", Style::new()),
            1,
            "a wide char that does not fit is dropped"
        );
    }

    #[test]
    fn to_lines_merges_styles_and_trims() {
        let mut f = Frame::with_capacity(8, 2);
        let red = Style::new().fg(Color::Red);
        let col = f.put_str(0, 0, "ab", red);
        f.put_str(0, col, "中c", Style::new());
        let lines = f.to_lines();
        assert_eq!(lines.len(), 2);
        let spans: Vec<_> = lines[0]
            .spans
            .iter()
            .map(|s| (s.content.to_string(), s.style))
            .collect();
        let plain = Style::new().fg(Color::Reset).bg(Color::Reset);
        assert_eq!(spans, vec![("ab".into(), red.bg(Color::Reset)), ("中c".into(), plain)]);
        assert_eq!(lines[1].width(), 0);
    }
}
