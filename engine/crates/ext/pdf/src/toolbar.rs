//! The PDF tab's mode toolbar: one bordered group, Scroll | Highlight | Pen | Shapes | Erase, with the active mode filled in
//! the accent colour and the key letter underlined (option A of the approved toolbar mock-up). The Shapes segment shows the
//! shape used last and opens a menu. No emoji, and the separators and icons follow the glyph tier. In a narrow column the
//! labels lose their spaces, then give way to their key letters.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_tui::theme::{Theme, Token};
use unicode_width::UnicodeWidthStr;

use crate::shapes::Tool;

/// What a click or a key does to the page: scroll it, or one of the marking modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Scroll and zoom (the default).
    Scroll,
    /// Select text to ask about, copy or note.
    Highlight,
    /// Draw ink.
    Pen,
    /// Draw the shape the menu has chosen.
    Shapes,
    /// Erase ink.
    Erase,
}

impl Mode {
    /// The modes, in toolbar order.
    pub const ALL: [Self; 5] = [Self::Scroll, Self::Highlight, Self::Pen, Self::Shapes, Self::Erase];

    /// The label on the toolbar.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Scroll => "Scroll",
            Self::Highlight => "Highlight",
            Self::Pen => "Pen",
            Self::Shapes => "Shapes",
            Self::Erase => "Erase",
        }
    }

    /// The key that selects the mode (`s`, `h`, `p`, `a`, `e`).
    #[must_use]
    pub fn key(self) -> char {
        match self {
            Self::Scroll => 's',
            Self::Highlight => 'h',
            Self::Pen => 'p',
            Self::Shapes => 'a',
            Self::Erase => 'e',
        }
    }

    /// The mode a key selects, `None` for any other key.
    #[must_use]
    pub fn from_key(key: char) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.key() == key.to_ascii_lowercase())
    }
}

/// Where one segment of the toolbar was drawn, for a click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    /// The mode the segment selects.
    pub mode: Mode,
    /// The segment's cells.
    pub area: Rect,
}

/// The separator between segments and at the ends, by glyph tier.
fn rule(tier: IconMode) -> &'static str {
    match tier {
        IconMode::Ascii => "|",
        IconMode::Unicode | IconMode::Nerd => "│",
    }
}

/// How much of the labels there is room for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Size {
    /// The label with a space on each side; the Shapes segment has the shape's icon before it.
    Full,
    /// The label alone.
    Tight,
    /// The key letter alone; the Shapes segment shows the shape's icon.
    Letters,
}

/// What the toolbar shows: the active mode, and the icon of the shape used last.
#[derive(Debug, Clone, Copy)]
pub struct Look {
    /// The mode whose segment is filled.
    pub active: Mode,
    /// The icon on the Shapes segment.
    pub shape: Tool,
    /// The glyph tier.
    pub tier: IconMode,
    /// Cells to leave free at the right end when the labels can do without them.
    pub reserve: u16,
}

/// The arrow that says a segment opens a menu.
fn menu_arrow(tier: IconMode) -> &'static str {
    match tier {
        IconMode::Nerd => "\u{f035d}",
        IconMode::Unicode => "↓",
        IconMode::Ascii => "v",
    }
}

/// The text of a segment, and which of its characters is the key.
fn segment_text(mode: Mode, size: Size, look: Look) -> (String, usize) {
    let icon = look.shape.icon(look.tier);
    let arrow = menu_arrow(look.tier);
    let text = match (size, mode) {
        (Size::Full, Mode::Shapes) => format!(" {icon} Shapes {arrow} "),
        (Size::Tight, Mode::Shapes) => format!("Shapes{arrow}"),
        (Size::Letters, Mode::Shapes) => format!("A{icon}"),
        (Size::Full, _) => format!(" {} ", mode.label()),
        (Size::Tight, _) => mode.label().to_owned(),
        (Size::Letters, _) => format!(" {} ", mode.key().to_ascii_uppercase()),
    };
    let label = text.find(mode.label()).map_or(0, |byte| text[..byte].chars().count());
    let key = text
        .chars()
        .skip(label)
        .position(|c| c.eq_ignore_ascii_case(&mode.key()))
        .map_or(0, |at| label + at);
    (text, key)
}

/// The cells the toolbar takes at `size`.
fn width_at(size: Size, look: Look) -> usize {
    let sep = UnicodeWidthStr::width(rule(look.tier));
    let labels = Mode::ALL.map(|mode| UnicodeWidthStr::width(segment_text(mode, size, look).0.as_str()) + sep);
    sep + labels.iter().sum::<usize>()
}

/// The largest labels that leave the reserved cells free, else the largest that fit.
fn size_for(width: u16, look: Look) -> Size {
    let fits = |size: Size, reserve: u16| width_at(size, look) + usize::from(reserve) <= usize::from(width);
    let labels = [Size::Full, Size::Tight];
    let roomy = labels.into_iter().find(|size| fits(*size, look.reserve));
    let close = labels.into_iter().rev().find(|size| fits(*size, 0));
    roomy.or(close).unwrap_or(Size::Letters)
}

/// Draws the toolbar into the one-row `area` with the active mode filled, and returns where each segment is, for clicks.
/// Segments are cut at the area's right edge when it is too narrow even for the key letters.
pub fn render(area: Rect, buf: &mut Buffer, theme: &Theme, look: Look) -> Vec<Hit> {
    let mut hits = Vec::with_capacity(Mode::ALL.len());
    if area.height == 0 || area.width == 0 {
        return hits;
    }
    let sep = rule(look.tier);
    let size = size_for(area.width, look);
    let style = theme.fg(Token::Border);
    let right = area.right();
    let room = |x: u16| usize::from(right.saturating_sub(x));
    let (mut x, _) = buf.set_stringn(area.x, area.y, sep, room(area.x), style);
    for mode in Mode::ALL {
        if x >= right {
            break;
        }
        let (text, key) = segment_text(mode, size, look);
        let (base, key_style) = if mode == look.active {
            let filled = theme.bg(Token::Accent).patch(theme.fg(Token::Text));
            (filled, filled.add_modifier(Modifier::UNDERLINED))
        } else {
            (
                theme.fg(Token::Muted),
                theme.fg(Token::Text).add_modifier(Modifier::UNDERLINED),
            )
        };
        let start = x;
        for (i, c) in text.chars().enumerate() {
            let mut utf8 = [0_u8; 4];
            let style = if i == key { key_style } else { base };
            (x, _) = buf.set_stringn(x, area.y, c.encode_utf8(&mut utf8), room(x), style);
        }
        hits.push(Hit {
            mode,
            area: Rect::new(start, area.y, x - start, 1),
        });
        (x, _) = buf.set_stringn(x, area.y, sep, room(x), style);
    }
    hits
}

#[cfg(test)]
mod tests {
    use ratatui::style::Modifier;
    use spidair_tui::theme::Theme;

    use super::*;

    /// Draws the toolbar at `width` cells and returns its row as text, with the hits.
    fn draw(tier: IconMode, active: Mode, width: u16) -> (String, Vec<Hit>, Buffer) {
        let area = Rect::new(0, 0, width, 1);
        let mut buf = Buffer::empty(area);
        let look = Look {
            active,
            shape: Tool::Rectangle,
            tier,
            reserve: 0,
        };
        let hits = render(area, &mut buf, &Theme::default(), look);
        let text: String = (0..width).map(|x| buf[(x, 0)].symbol().to_owned()).collect();
        (text.trim_end().to_owned(), hits, buf)
    }

    #[test]
    fn the_toolbar_in_the_nerd_tier_has_the_full_labels() {
        let (text, _, _) = draw(IconMode::Nerd, Mode::Highlight, 60);
        insta::assert_snapshot!("toolbar_nerd_60", text);
    }

    #[test]
    fn the_toolbar_in_the_unicode_tier_has_the_full_labels() {
        let (text, _, _) = draw(IconMode::Unicode, Mode::Highlight, 60);
        insta::assert_snapshot!("toolbar_unicode_60", text);
    }

    #[test]
    fn the_toolbar_in_the_ascii_tier_has_the_full_labels_and_ascii_rules() {
        let (text, _, _) = draw(IconMode::Ascii, Mode::Highlight, 60);
        insta::assert_snapshot!("toolbar_ascii_60", text);
        assert!(text.is_ascii(), "{text:?}");
    }

    #[test]
    fn a_narrow_toolbar_shows_the_key_letters_and_stays_ascii_in_the_ascii_tier() {
        let (text, hits, _) = draw(IconMode::Ascii, Mode::Pen, 18);
        insta::assert_snapshot!("toolbar_ascii_narrow_18", text);
        assert_eq!(hits.iter().map(|h| h.mode).collect::<Vec<_>>(), Mode::ALL.to_vec());
    }

    #[test]
    fn a_column_of_the_default_width_has_the_labels_and_room_beside_them() {
        let look = |reserve| Look {
            active: Mode::Pen,
            shape: Tool::Arrow,
            tier: IconMode::Unicode,
            reserve,
        };
        assert_eq!(size_for(60, look(8)), Size::Full);
        assert_eq!(size_for(50, look(8)), Size::Tight);
        assert_eq!(size_for(38, look(8)), Size::Tight, "the labels go before the free room");
        assert_eq!(size_for(30, look(8)), Size::Letters);
    }

    #[test]
    fn the_shapes_segment_shows_the_shape_used_last_and_its_key_is_underlined() {
        let (text, hits, buf) = draw(IconMode::Unicode, Mode::Scroll, 60);
        assert!(text.contains("[] Shapes ↓"), "{text}");
        let area = hits.iter().find(|h| h.mode == Mode::Shapes).expect("the segment").area;
        let underlined: String = (area.x..area.right())
            .filter(|x| buf[(*x, 0)].style().add_modifier.contains(Modifier::UNDERLINED))
            .map(|x| buf[(x, 0)].symbol())
            .collect();
        assert_eq!(underlined, "a");
    }

    #[test]
    fn the_active_mode_is_filled_and_its_key_letter_is_underlined() {
        let (_, _, buf) = draw(IconMode::Unicode, Mode::Pen, 60);
        let (_, hits, _) = draw(IconMode::Unicode, Mode::Pen, 60);
        let pen = hits.iter().find(|h| h.mode == Mode::Pen).expect("the pen segment");
        let filled = buf[(pen.area.x + 1, 0)].style();
        assert_eq!(
            filled.bg,
            Theme::default().bg(Token::Accent).bg,
            "the active segment is filled"
        );
        let scroll = hits
            .iter()
            .find(|h| h.mode == Mode::Scroll)
            .expect("the scroll segment");
        assert_ne!(
            buf[(scroll.area.x + 1, 0)].style().bg,
            filled.bg,
            "an inactive segment is not"
        );
        assert!(
            buf[(pen.area.x + 1, 0)]
                .style()
                .add_modifier
                .contains(Modifier::UNDERLINED)
        );
    }

    #[test]
    fn a_click_position_names_the_mode_of_its_segment() {
        let (_, hits, buf) = draw(IconMode::Unicode, Mode::Scroll, 60);
        assert_eq!(hits.len(), Mode::ALL.len());
        for hit in &hits {
            let cells: String = (hit.area.x..hit.area.right()).map(|x| buf[(x, 0)].symbol()).collect();
            assert!(
                cells.contains(hit.mode.label()),
                "a click on {cells:?} selects {:?}",
                hit.mode
            );
        }
    }

    #[test]
    fn the_keys_s_h_p_a_e_select_their_modes_in_any_case() {
        assert_eq!(Mode::from_key('s'), Some(Mode::Scroll));
        assert_eq!(Mode::from_key('H'), Some(Mode::Highlight));
        assert_eq!(Mode::from_key('p'), Some(Mode::Pen));
        assert_eq!(Mode::from_key('a'), Some(Mode::Shapes));
        assert_eq!(Mode::from_key('E'), Some(Mode::Erase));
        assert_eq!(Mode::from_key('x'), None);
    }
}
