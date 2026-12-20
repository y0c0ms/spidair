//! The PDF tab's mode toolbar: one bordered group, Scroll | Highlight | Pen | Erase, with the active mode filled in the
//! accent colour and the key letter underlined (option A of the approved toolbar mock-up). Plain text only: no emoji,
//! and the separators follow the glyph tier, so it renders the same in nerd, unicode and ascii.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_tui::theme::{Theme, Token};
use unicode_width::UnicodeWidthStr;

/// What a click or a key does to the page: scroll it, or the three marking modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Scroll and zoom (the default).
    Scroll,
    /// Select text to ask about, copy or note.
    Highlight,
    /// Draw ink.
    Pen,
    /// Erase ink.
    Erase,
}

impl Mode {
    /// The four modes, in toolbar order.
    pub const ALL: [Self; 4] = [Self::Scroll, Self::Highlight, Self::Pen, Self::Erase];

    /// The label on the toolbar.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Scroll => "Scroll",
            Self::Highlight => "Highlight",
            Self::Pen => "Pen",
            Self::Erase => "Erase",
        }
    }

    /// The key that selects the mode (`s`, `h`, `p`, `e`).
    #[must_use]
    pub fn key(self) -> char {
        match self {
            Self::Scroll => 's',
            Self::Highlight => 'h',
            Self::Pen => 'p',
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

/// The cells one segment takes: the label with a space each side, or the key letter alone when `short`.
fn segment_text(mode: Mode, short: bool) -> String {
    if short {
        format!(" {} ", mode.label().chars().next().unwrap_or(' '))
    } else {
        format!(" {} ", mode.label())
    }
}

/// Whether the full labels fit in `width` cells; otherwise the segments show only their key letters.
fn full_fits(width: u16, tier: IconMode) -> bool {
    let sep = UnicodeWidthStr::width(rule(tier));
    let needed: usize = sep
        + Mode::ALL
            .iter()
            .map(|m| UnicodeWidthStr::width(segment_text(*m, false).as_str()) + sep)
            .sum::<usize>();
    usize::from(width) >= needed
}

/// Draws the toolbar into the one-row `area` with `active` filled, and returns where each segment is, for clicks.
/// Segments are cut at the area's right edge when it is too narrow even for the key letters.
pub fn render(area: Rect, buf: &mut Buffer, theme: &Theme, active: Mode, tier: IconMode) -> Vec<Hit> {
    let mut hits = Vec::with_capacity(Mode::ALL.len());
    if area.height == 0 || area.width == 0 {
        return hits;
    }
    let sep = rule(tier);
    let sep_w = u16::try_from(UnicodeWidthStr::width(sep)).unwrap_or(1);
    let short = !full_fits(area.width, tier);
    let style = theme.fg(Token::Border);
    let mut x = area.x;
    let right = area.right();
    buf.set_stringn(x, area.y, sep, usize::from(right.saturating_sub(x)), style);
    x = x.saturating_add(sep_w);
    for mode in Mode::ALL {
        if x >= right {
            break;
        }
        let text = segment_text(mode, short);
        let width = u16::try_from(UnicodeWidthStr::width(text.as_str())).unwrap_or(0);
        let seg = Rect::new(x, area.y, width.min(right - x), 1);
        let (base, key_style) = if mode == active {
            let filled = theme.bg(Token::Accent).patch(theme.fg(Token::Text));
            (filled, filled.add_modifier(Modifier::UNDERLINED))
        } else {
            (
                theme.fg(Token::Muted),
                theme.fg(Token::Text).add_modifier(Modifier::UNDERLINED),
            )
        };
        buf.set_stringn(x, area.y, " ", 1, base);
        let body: String = text.chars().skip(1).collect();
        let mut chars = body.chars();
        let first: String = chars.next().map(String::from).unwrap_or_default();
        let rest: String = chars.collect();
        let fw = u16::try_from(UnicodeWidthStr::width(first.as_str())).unwrap_or(0);
        buf.set_stringn(x + 1, area.y, &first, usize::from(seg.width), key_style);
        buf.set_stringn(
            x + 1 + fw,
            area.y,
            &rest,
            usize::from(seg.width.saturating_sub(1 + fw)),
            base,
        );
        hits.push(Hit { mode, area: seg });
        x = x.saturating_add(width);
        if x < right {
            buf.set_stringn(x, area.y, sep, usize::from(right - x), style);
            x = x.saturating_add(sep_w);
        }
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
        let hits = render(area, &mut buf, &Theme::default(), active, tier);
        let text: String = (0..width).map(|x| buf[(x, 0)].symbol().to_owned()).collect();
        (text.trim_end().to_owned(), hits, buf)
    }

    #[test]
    fn the_toolbar_in_the_nerd_tier_has_the_full_labels() {
        let (text, _, _) = draw(IconMode::Nerd, Mode::Highlight, 40);
        insta::assert_snapshot!("toolbar_nerd_40", text);
    }

    #[test]
    fn the_toolbar_in_the_unicode_tier_has_the_full_labels() {
        let (text, _, _) = draw(IconMode::Unicode, Mode::Highlight, 40);
        insta::assert_snapshot!("toolbar_unicode_40", text);
    }

    #[test]
    fn the_toolbar_in_the_ascii_tier_has_the_full_labels_and_ascii_rules() {
        let (text, _, _) = draw(IconMode::Ascii, Mode::Highlight, 40);
        insta::assert_snapshot!("toolbar_ascii_40", text);
        assert!(text.is_ascii(), "{text:?}");
    }

    #[test]
    fn a_narrow_toolbar_shows_the_key_letters_and_stays_ascii_in_the_ascii_tier() {
        let (text, hits, _) = draw(IconMode::Ascii, Mode::Pen, 18);
        insta::assert_snapshot!("toolbar_ascii_narrow_18", text);
        assert_eq!(hits.iter().map(|h| h.mode).collect::<Vec<_>>(), Mode::ALL.to_vec());
    }

    #[test]
    fn the_active_mode_is_filled_and_its_key_letter_is_underlined() {
        let (_, _, buf) = draw(IconMode::Unicode, Mode::Pen, 40);
        let (_, hits, _) = draw(IconMode::Unicode, Mode::Pen, 40);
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
        let (_, hits, _) = draw(IconMode::Unicode, Mode::Scroll, 40);
        let erase = hits.iter().find(|h| h.mode == Mode::Erase).expect("the erase segment");
        assert!(erase.area.x > 0 && erase.area.width >= 1);
        assert_eq!(erase.mode, Mode::Erase);
    }

    #[test]
    fn the_keys_s_h_p_e_select_their_modes_in_any_case() {
        assert_eq!(Mode::from_key('s'), Some(Mode::Scroll));
        assert_eq!(Mode::from_key('H'), Some(Mode::Highlight));
        assert_eq!(Mode::from_key('p'), Some(Mode::Pen));
        assert_eq!(Mode::from_key('E'), Some(Mode::Erase));
        assert_eq!(Mode::from_key('x'), None);
    }
}
