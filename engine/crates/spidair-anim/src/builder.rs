// Vendored from cellophane (https://github.com/km-clay/cellophane, MIT, see LICENSE-cellophane),
// commit 2f4b62cb9729f021f3489b11b77b4e482eaaa88d, src/frame.rs (`FrameBuilder`).
// Changes: ratatui colors (SGR 30-37/90-97 map to named colors); SGR attribute resets (22-29), blink, colon
// sub-parameters (38:2::r:g:b) and empty `ESC[m`; tab and backspace; zero-width chars (combining marks,
// variation selectors) join the previous cell; wide chars wrap instead of overflowing; rows are created when
// written, so a trailing newline adds no blank row; parser and state are split instead of `mem::take`; the SGR
// state is a `Pen` shared with `FrameBuilder::line` (one line of ANSI text to ratatui spans, no grid).

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

use crate::frame::{Cell, CellFlags, Frame};

const ZWJ: char = '\u{200D}';
const TAB: usize = 8;
const ANSI: [Color; 16] = [
    Color::Black,
    Color::Red,
    Color::Green,
    Color::Yellow,
    Color::Blue,
    Color::Magenta,
    Color::Cyan,
    Color::Gray,
    Color::DarkGray,
    Color::LightRed,
    Color::LightGreen,
    Color::LightYellow,
    Color::LightBlue,
    Color::LightMagenta,
    Color::LightCyan,
    Color::White,
];
/// SGR codes that set a flag, and the codes that clear flags.
const SET: [(u16, CellFlags); 9] = [
    (1, CellFlags::BOLD),
    (2, CellFlags::DIM),
    (3, CellFlags::ITALIC),
    (4, CellFlags::UNDERLINE),
    (5, CellFlags::BLINK),
    (6, CellFlags::BLINK),
    (7, CellFlags::INVERSE),
    (8, CellFlags::HIDDEN),
    (9, CellFlags::STRIKETHROUGH),
];
const CLEAR: [(u16, CellFlags); 7] = [
    (22, CellFlags::BOLD.union(CellFlags::DIM)),
    (23, CellFlags::ITALIC),
    (24, CellFlags::UNDERLINE),
    (25, CellFlags::BLINK),
    (27, CellFlags::INVERSE),
    (28, CellFlags::HIDDEN),
    (29, CellFlags::STRIKETHROUGH),
];

/// Parses ANSI-escaped text into a [`Frame`] with a VTE state machine: SGR attributes, 16/256/24-bit colors,
/// wide chars and ZWJ sequences. Text wraps at `cols`; rows are added as needed.
///
/// ```
/// use spidair_anim::FrameBuilder;
/// let mut b = FrameBuilder::new(80, 0);
/// b.feed_str("Hello, \x1b[1;31mworld\x1b[0m!");
/// let lines = b.build().to_lines();
/// assert_eq!(lines[0].spans.len(), 3);
/// ```
pub struct FrameBuilder {
    parser: vte::Parser,
    state: State,
}

struct State {
    frame: Frame,
    row: usize,
    col: usize,
    cols: usize,
    last_pos: Option<(usize, usize)>,
    pending_zwj: bool,
    pen: Pen,
}

/// The SGR state: colors and attributes for the next printed char.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Pen {
    fg: Color,
    bg: Color,
    flags: CellFlags,
}

impl Default for Pen {
    fn default() -> Self {
        Self {
            fg: Color::Reset,
            bg: Color::Reset,
            flags: CellFlags::empty(),
        }
    }
}

impl FrameBuilder {
    /// A builder for a grid `cols` wide with at least `rows` rows.
    pub fn new(cols: usize, rows: usize) -> Self {
        let state = State {
            frame: Frame::with_capacity(cols, rows),
            row: 0,
            col: 0,
            cols,
            last_pos: None,
            pending_zwj: false,
            pen: Pen::default(),
        };
        Self {
            parser: vte::Parser::new(),
            state,
        }
    }
    /// Feed raw bytes (e.g. command output). Escape sequences may be split across calls.
    pub fn feed_bytes(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.state, bytes);
    }
    /// Feed a string.
    pub fn feed_str(&mut self, s: &str) {
        self.feed_bytes(s.as_bytes());
    }
    /// The finished frame.
    pub fn build(self) -> Frame {
        self.state.frame
    }

    /// One line of ANSI text as styled spans, without a grid: SGR sets the style (colors that were never set or
    /// were reset stay unset, so a style under the line shows through), tabs become three spaces (Pi's tab width),
    /// other control chars and all other escape sequences (cursor moves, OSC titles, OSC 8 link markers, APC) are
    /// dropped; the text inside an OSC 8 link stays. APC strings end at ST (`ESC \`) only, as ECMA-48 says: a
    /// BEL-terminated APC (Pi's internal cursor marker) hides the text up to the next ST.
    ///
    /// ```
    /// use spidair_anim::FrameBuilder;
    /// let line = FrameBuilder::line("a\x1b[1;31mb\x1b]8;;https://x\x07c\x1b]8;;\x07\x1b[0m");
    /// assert_eq!(line.spans.len(), 2);
    /// assert_eq!(line.to_string(), "abc");
    /// ```
    pub fn line(text: &str) -> Line<'static> {
        let mut sink = LineSink::default();
        vte::Parser::new().advance(&mut sink, text.as_bytes());
        sink.flush();
        Line::from(sink.spans)
    }
}

/// Collects printed text into spans of equal style (see [`FrameBuilder::line`]).
#[derive(Default)]
struct LineSink {
    spans: Vec<Span<'static>>,
    text: String,
    pen: Pen,
    text_pen: Pen,
}

impl LineSink {
    fn push(&mut self, s: &str) {
        if self.pen != self.text_pen {
            self.flush();
            self.text_pen = self.pen;
        }
        self.text.push_str(s);
    }

    fn flush(&mut self) {
        if !self.text.is_empty() {
            let set = |c: Color| (c != Color::Reset).then_some(c);
            let p = self.text_pen;
            let style = Style {
                fg: set(p.fg),
                bg: set(p.bg),
                add_modifier: p.flags.modifier(),
                ..Style::default()
            };
            self.spans.push(Span::styled(std::mem::take(&mut self.text), style));
        }
    }
}

impl vte::Perform for LineSink {
    fn print(&mut self, c: char) {
        self.push(c.encode_utf8(&mut [0; 4]));
    }

    fn execute(&mut self, byte: u8) {
        if byte == b'\t' {
            self.push("   ");
        }
    }

    fn csi_dispatch(&mut self, params: &vte::Params, intermediates: &[u8], _ignore: bool, action: char) {
        if action == 'm' && intermediates.is_empty() {
            self.pen.sgr(params);
        }
    }
}

impl State {
    fn ensure_row(&mut self) {
        while self.frame.height() <= self.row {
            self.frame.push_row(self.cols);
        }
    }

    /// Zero-width chars and the char after a ZWJ extend the previous cell. Returns `true` when `c` was joined.
    fn join(&mut self, c: char, width: usize) -> bool {
        if !(width == 0 || self.pending_zwj) {
            return false;
        }
        let Some(cell) = self.last_pos.and_then(|(r, col)| self.frame.get_cell_mut(r, col)) else {
            return false;
        };
        cell.push_char(c);
        self.pending_zwj = c == ZWJ;
        true
    }
}

impl Pen {
    fn sgr(&mut self, params: &vte::Params) {
        if params.is_empty() {
            self.reset();
        }
        let groups: Vec<&[u16]> = params.into_iter().collect();
        let mut i = 0;
        while i < groups.len() {
            let group = groups[i];
            i += 1;
            if group.len() > 1 {
                self.sgr_colon(group);
            } else if let Some(&p) = group.first() {
                i += self.sgr_one(p, &groups[i..]);
            }
        }
    }

    /// Applies one semicolon SGR code `p`; `rest` are the groups after it. Returns how many of them the code took.
    fn sgr_one(&mut self, p: u16, rest: &[&[u16]]) -> usize {
        match p {
            0 => self.reset(),
            30..=37 => self.fg = ANSI[usize::from(p - 30)],
            90..=97 => self.fg = ANSI[usize::from(p - 82)],
            40..=47 => self.bg = ANSI[usize::from(p - 40)],
            100..=107 => self.bg = ANSI[usize::from(p - 92)],
            39 => self.fg = Color::Reset,
            49 => self.bg = Color::Reset,
            38 => {
                let (color, used) = extended(rest);
                if let Some(color) = color {
                    self.fg = color;
                }
                return used;
            }
            48 => {
                let (color, used) = extended(rest);
                if let Some(color) = color {
                    self.bg = color;
                }
                return used;
            }
            _ => self.flag(p),
        }
        0
    }

    fn sgr_colon(&mut self, group: &[u16]) {
        match group {
            [4, sub] => match *sub {
                0 => self.flags.remove(CellFlags::UNDERLINE),
                1..=5 => self.flags.insert(CellFlags::UNDERLINE),
                _ => {}
            },
            [38, rest @ ..] => {
                if let Some(color) = colon_color(rest) {
                    self.fg = color;
                }
            }
            [48, rest @ ..] => {
                if let Some(color) = colon_color(rest) {
                    self.bg = color;
                }
            }
            _ => {}
        }
    }

    fn flag(&mut self, p: u16) {
        if let Some((_, f)) = SET.iter().find(|(c, _)| *c == p) {
            self.flags.insert(*f);
        } else if let Some((_, f)) = CLEAR.iter().find(|(c, _)| *c == p) {
            self.flags.remove(*f);
        }
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

/// A colon-form colour after SGR 38/48: `5:n` (256 colours) or `2:r:g:b` / `2::r:g:b` (24-bit; an empty colour space
/// slot is skipped).
fn colon_color(rest: &[u16]) -> Option<Color> {
    let byte = |v: u16| u8::try_from(v).ok();
    match rest.first().copied()? {
        5 => Some(Color::Indexed(byte(*rest.get(1)?)?)),
        2 => {
            let values: Vec<u16> = rest.iter().copied().skip(1).collect();
            let rgb: &[u16] = if values.len() == 4 { &values[1..] } else { &values };
            let [r, g, b] = rgb else { return None };
            Some(Color::Rgb(byte(*r)?, byte(*g)?, byte(*b)?))
        }
        _ => None,
    }
}

/// The colour after semicolon-form SGR 38/48: `5;n` (256 colours) or `2;r;g;b` (24-bit), and how many following
/// parameters it took (`1` for an unknown selector, so `38;7` does not leave `7` as a second SGR code). The arguments
/// are consumed whatever their value: a bad channel does not turn the numbers after it into SGR codes.
fn extended(groups: &[&[u16]]) -> (Option<Color>, usize) {
    let at = |i: usize| groups.get(i).and_then(|g| g.first()).copied();
    let byte = |v: u16| u8::try_from(v).ok();
    match at(0) {
        Some(5) => {
            let color = at(1).and_then(byte).map(Color::Indexed);
            (color, 2.min(groups.len()))
        }
        Some(2) => {
            let color = match (at(1), at(2), at(3)) {
                (Some(r), Some(g), Some(b)) => match (byte(r), byte(g), byte(b)) {
                    (Some(r), Some(g), Some(b)) => Some(Color::Rgb(r, g, b)),
                    _ => None,
                },
                _ => None,
            };
            (color, 4.min(groups.len()))
        }
        Some(_) => (None, 1.min(groups.len())),
        None => (None, 0),
    }
}

impl vte::Perform for State {
    fn print(&mut self, c: char) {
        let width = c.width().unwrap_or(0);
        if self.join(c, width) {
            return;
        }
        self.pending_zwj = false;
        if self.col > 0 && self.col + width > self.cols {
            self.col = 0;
            self.row += 1;
        }
        self.ensure_row();
        let Some(cell) = self.frame.get_cell_mut(self.row, self.col) else {
            return;
        };
        *cell = Cell::new(c, self.pen.fg, self.pen.bg, self.pen.flags);
        self.last_pos = Some((self.row, self.col));
        if width > 1
            && let Some(next) = self.frame.get_cell_mut(self.row, self.col + 1)
        {
            *next = Cell::default().with_flags(CellFlags::WIDE_CONTINUATION);
        }
        self.col += width;
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' => {
                self.row += 1;
                self.col = 0;
            }
            b'\r' => self.col = 0,
            b'\t' => self.col = ((self.col / TAB + 1) * TAB).min(self.cols),
            0x08 => self.col = self.col.saturating_sub(1),
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &vte::Params, intermediates: &[u8], _ignore: bool, action: char) {
        if action == 'm' && intermediates.is_empty() {
            self.pen.sgr(params);
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::Modifier;

    use super::*;

    fn build(cols: usize, s: &str) -> Frame {
        let mut b = FrameBuilder::new(cols, 0);
        b.feed_str(s);
        b.build()
    }

    fn cell(f: &Frame, row: usize, col: usize) -> &Cell {
        f.get_cell(row, col).unwrap()
    }

    #[test]
    fn sgr_colors_16_256_rgb() {
        let f = build(
            20,
            "\x1b[31ma\x1b[92mb\x1b[44mc\x1b[103md\x1b[38;5;208me\x1b[48;2;1;2;3mf\x1b[39;49mg",
        );
        let fg: Vec<_> = (0..7).map(|c| cell(&f, 0, c).fg()).collect();
        let bg: Vec<_> = (0..7).map(|c| cell(&f, 0, c).bg()).collect();
        assert_eq!(
            fg[..6],
            [
                Color::Red,
                Color::LightGreen,
                Color::LightGreen,
                Color::LightGreen,
                Color::Indexed(208),
                Color::Indexed(208)
            ]
        );
        assert_eq!(
            bg[2..6],
            [Color::Blue, Color::LightYellow, Color::LightYellow, Color::Rgb(1, 2, 3)]
        );
        assert_eq!((fg[6], bg[6]), (Color::Reset, Color::Reset));
    }

    #[test]
    fn sgr_colon_form_and_bad_params() {
        let f = build(10, "\x1b[38:2::10:20:30ma\x1b[38;2;300;1;1mb\x1b[38;7mc\x1b[38;5md");
        assert_eq!(cell(&f, 0, 0).fg(), Color::Rgb(10, 20, 30));
        assert_eq!(
            cell(&f, 0, 1).fg(),
            Color::Rgb(10, 20, 30),
            "out of range keeps the color"
        );
        assert_eq!(cell(&f, 0, 3).fg(), Color::Rgb(10, 20, 30));
    }

    #[test]
    fn private_csi_markers_are_not_sgr() {
        let f = build(10, "\x1b[>4;2ma\x1b[?4mb");
        assert_eq!(cell(&f, 0, 0).fg(), Color::Reset);
        assert_eq!(cell(&f, 0, 0).flags(), CellFlags::empty());
        assert_eq!(cell(&f, 0, 1).flags(), CellFlags::empty());
        let line = FrameBuilder::line("\x1b[>4;2mx");
        assert_eq!(line.spans.len(), 1);
        assert_eq!(line.spans[0].style, Style::new());
    }

    #[test]
    fn colon_subparameters_are_one_sgr_code_and_bad_colors_are_consumed() {
        let f = build(
            12,
            "\x1b[4:3ma\x1b[4:0mb\x1b[4;3mc\x1b[4:0m\x1b[23m\x1b[38;2;300;1;1md\x1b[58:2::1:2:3me",
        );
        assert_eq!(cell(&f, 0, 0).flags(), CellFlags::UNDERLINE);
        assert_eq!(cell(&f, 0, 1).flags(), CellFlags::empty());
        assert_eq!(
            cell(&f, 0, 2).flags(),
            CellFlags::UNDERLINE | CellFlags::ITALIC,
            "semicolon 4;3 is two codes, colon 4:3 only underline"
        );
        assert_eq!(
            cell(&f, 0, 3).flags(),
            CellFlags::empty(),
            "the bad 38;2 channels are consumed, not taken as bold"
        );
        assert_eq!(cell(&f, 0, 3).fg(), Color::Reset);
        assert_eq!(
            cell(&f, 0, 4).flags(),
            CellFlags::empty(),
            "underline colour 58 changes no text style"
        );
    }

    #[test]
    fn colon_foreground_and_background_colors_apply() {
        let f = build(10, "\x1b[38:5:208ma\x1b[48:2::1:2:3mb");
        assert_eq!(cell(&f, 0, 0).fg(), Color::Indexed(208));
        assert_eq!(cell(&f, 0, 1).bg(), Color::Rgb(1, 2, 3));
    }

    #[test]
    fn sgr_attributes_and_resets() {
        let f = build(
            10,
            "\x1b[1;3;4ma\x1b[22mb\x1b[23;24mc\x1b[2;5;7;8;9md\x1b[0me\x1b[1mf\x1b[mg\x1b[25;27;28;29mh",
        );
        assert_eq!(
            cell(&f, 0, 0).flags(),
            CellFlags::BOLD | CellFlags::ITALIC | CellFlags::UNDERLINE
        );
        assert_eq!(cell(&f, 0, 1).flags(), CellFlags::ITALIC | CellFlags::UNDERLINE);
        assert_eq!(cell(&f, 0, 2).flags(), CellFlags::empty());
        let all = CellFlags::DIM | CellFlags::BLINK | CellFlags::INVERSE | CellFlags::HIDDEN | CellFlags::STRIKETHROUGH;
        assert_eq!(cell(&f, 0, 3).flags(), all);
        assert_eq!(cell(&f, 0, 4).flags(), CellFlags::empty());
        assert_eq!(cell(&f, 0, 5).flags(), CellFlags::BOLD);
        assert_eq!(cell(&f, 0, 6).flags(), CellFlags::empty(), "ESC[m resets");
    }

    #[test]
    fn wide_chars_wrap_and_mark_continuation() {
        let f = build(3, "a中中");
        assert_eq!(cell(&f, 0, 1).ch().to_string(), "中");
        assert!(cell(&f, 0, 2).flags().contains(CellFlags::WIDE_CONTINUATION));
        assert_eq!(
            cell(&f, 1, 0).ch().to_string(),
            "中",
            "does not fit in the last column: wraps"
        );
        assert_eq!(f.height(), 2);
    }

    #[test]
    fn zwj_and_combining_join_previous_cell() {
        let f = build(5, "👩\u{200D}👧x e\u{301}");
        assert_eq!(cell(&f, 0, 0).ch().to_string(), "👩\u{200D}👧");
        assert_eq!(cell(&f, 0, 2).ch().as_char(), Some('x'));
        assert_eq!(cell(&f, 0, 4).ch().to_string(), "e\u{301}");
    }

    #[test]
    fn control_chars_and_rows() {
        let f = build(12, "abc\rX\tY\x08Z\n\nlast\n");
        assert_eq!(
            f.height(),
            3,
            "rows appear when written; the trailing newline adds none"
        );
        let line: String = f.to_lines()[0].spans.iter().map(|s| s.content.to_string()).collect();
        assert_eq!(line, "Xbc     Z");
        assert_eq!(f.to_lines()[1].width(), 0);
        let wrapped = build(2, "abcde");
        assert_eq!(wrapped.height(), 3);
    }

    #[test]
    fn split_escape_and_other_csi_ignored() {
        let mut b = FrameBuilder::new(5, 2);
        b.feed_bytes(b"\x1b[3");
        b.feed_bytes(b"1mr\x1b[2Kq");
        let f = b.build();
        assert_eq!(f.height(), 2);
        assert_eq!((cell(&f, 0, 0).fg(), cell(&f, 0, 1).fg()), (Color::Red, Color::Red));
        assert_eq!(cell(&f, 0, 1).ch().as_char(), Some('q'));
    }

    fn spans(line: &Line<'_>) -> Vec<(String, Style)> {
        line.spans.iter().map(|s| (s.content.to_string(), s.style)).collect()
    }

    #[test]
    fn line_styles_spans_and_leaves_unset_colors_unset() {
        let line = FrameBuilder::line("a\x1b[1;38;5;208mb\x1b[48;2;1;2;3;3mc\x1b[22;23;39md\x1b[0me");
        let bold = Modifier::BOLD;
        assert_eq!(
            spans(&line),
            vec![
                ("a".into(), Style::new()),
                ("b".into(), Style::new().fg(Color::Indexed(208)).add_modifier(bold)),
                (
                    "c".into(),
                    Style::new()
                        .fg(Color::Indexed(208))
                        .bg(Color::Rgb(1, 2, 3))
                        .add_modifier(bold | Modifier::ITALIC)
                ),
                ("d".into(), Style::new().bg(Color::Rgb(1, 2, 3))),
                ("e".into(), Style::new()),
            ]
        );
    }

    #[test]
    fn line_drops_other_escapes_and_controls() {
        let line = FrameBuilder::line(
            "\x1b[2J\x1b]0;title\x07x\ty\r\n\x1b]8;;https://e.com\x1b\\link\x1b]8;;\x1b\\\x1b_pi:c\x1b\\!",
        );
        assert_eq!(line.to_string(), "x   ylink!");
        assert_eq!(line.spans.len(), 1, "escapes without SGR do not split spans");
        assert_eq!(FrameBuilder::line("").spans.len(), 0);
        assert_eq!(
            FrameBuilder::line("\x1b[31m").spans.len(),
            0,
            "style without text adds no span"
        );
    }
}
