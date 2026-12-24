//! The browser column's header row and foot row: the four buttons (back, forward, reload, pick) and the URL field, and the
//! foot's hint. Drawing only: the state comes in as a [`Header`], and the clicks are decided by the view (see
//! `geometry` for the cells).
//!
//! Each button is a fixed slot (a blank, the glyph, a blank) on the theme's button background. A disabled button (no
//! history in that direction) is dim, has no hover and does nothing when clicked. The pick button is reversed while pick
//! mode is on. While the page loads, the reload button shows a spinner (braille; `|/-\` in ASCII; a still frame with
//! low motion). The glyphs follow the icon mode: Nerd (`nf-md-arrow_left`, `arrow_right`, `refresh`), Unicode `←` `→`
//! `↻`, ASCII `<` `>` `r`; the pick button is `⌖`, or `+` in ASCII.

use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::geometry::{BUTTON_WIDTH, BUTTONS, Button, FIELD_OFFSET};
use super::url::UrlLine;
use crate::prompt_frame::icons::{self, IconMode};
use crate::text::slice_or_empty;
use crate::theme::{Theme, Token};

/// The field's placeholder while it has no URL.
const PLACEHOLDER: &str = "Search or type a URL";
/// The foot's hint while the field is not being edited and the page does not have the keys.
const HINT: &str = "p/F6 url · ctrl+l in page · ctrl+r reload · alt+←/→ history";
/// The foot's hint while the page has the keys: every printable key goes to it, not to the prompt.
const HINT_PAGE: &str = "page has the keys · esc releases · ctrl+l url";
/// The foot's hint while the field is being edited.
const HINT_EDITING: &str = "enter go · esc cancel";
/// Milliseconds one spinner frame lasts.
const SPINNER_MS: u64 = 100;

/// Which of the foot's three hints shows: who has the keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hint {
    /// The prompt has them: the browser is a column the operator has not clicked into.
    Prompt,
    /// The URL line has them.
    Editing,
    /// The page has them: every printable key goes to it.
    Page,
}

/// How the header is drawn: the colours, the glyph set and the clock.
#[derive(Clone, Copy)]
pub struct Look<'a> {
    /// The colours.
    pub theme: &'a Theme,
    /// The icon set of the buttons.
    pub icons: IconMode,
    /// The time of this frame (the spinner's clock).
    pub now: Instant,
    /// Low motion: the spinner stays on one frame.
    pub low_motion: bool,
}

/// What the pointer is over in the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hover {
    /// An enabled button.
    Button(Button),
    /// The URL field.
    Field,
}

/// The state the header shows.
pub(super) struct Header<'a> {
    /// Whether each button of [`BUTTONS`] can be pressed (history needs the last `nav`, reload and pick a stream).
    pub(super) enabled: [bool; 4],
    /// Pick mode is on.
    pub(super) picking: bool,
    /// The page is loading (or the browser is opening): the reload button shows the spinner.
    pub(super) loading: bool,
    /// The pointer is over this part.
    pub(super) hover: Option<Hover>,
    /// The URL line while it is being edited.
    pub(super) editing: Option<&'a UrlLine>,
    /// The URL to show while not editing; empty shows the placeholder.
    pub(super) url: &'a str,
    /// Milliseconds on the view's clock.
    pub(super) ms: u64,
}

/// The glyph of `button` in `mode`.
pub(super) fn glyph(button: Button, mode: IconMode) -> &'static str {
    match (button, mode) {
        (Button::Back, IconMode::Nerd) => "\u{F004D}",
        (Button::Forward, IconMode::Nerd) => "\u{F0054}",
        (Button::Reload, IconMode::Nerd) => "\u{F0450}",
        (Button::Back, IconMode::Unicode) => "←",
        (Button::Forward, IconMode::Unicode) => "→",
        (Button::Reload, IconMode::Unicode) => icons::glyphs(mode).reload,
        (Button::Back, IconMode::Ascii) => "<",
        (Button::Forward, IconMode::Ascii) => ">",
        (Button::Reload, IconMode::Ascii) => "r",
        (Button::Pick, IconMode::Ascii) => "+",
        (Button::Pick, IconMode::Nerd) => "⌖",
        (Button::Pick, IconMode::Unicode) => icons::glyphs(mode).pick,
    }
}

/// The mark that replaces cut text: `…`, or `...` in ASCII.
pub(super) fn ellipsis(mode: IconMode) -> &'static str {
    if mode == IconMode::Ascii { "..." } else { "…" }
}

/// The spinner frame for `ms` on the view's clock: braille, or `|/-\` in ASCII; frame 0 with low motion.
fn spinner(mode: IconMode, ms: u64, low_motion: bool) -> &'static str {
    let frames = icons::glyphs(mode).spinner;
    let index = if low_motion { 0 } else { ms / SPINNER_MS };
    let len = u64::try_from(frames.len()).unwrap_or(1).max(1);
    frames
        .get(usize::try_from(index % len).unwrap_or(0))
        .copied()
        .unwrap_or(" ")
}

impl Header<'_> {
    /// Whether `button` can be pressed.
    fn enabled(&self, button: Button) -> bool {
        BUTTONS
            .iter()
            .position(|b| *b == button)
            .and_then(|i| self.enabled.get(i))
            .copied()
            .unwrap_or(false)
    }
}

/// Draws the header into the one-row `area`.
pub(super) fn draw(area: Rect, buf: &mut Buffer, header: &Header<'_>, look: Look<'_>) {
    let theme = look.theme;
    let right = area.right();
    for (i, button) in BUTTONS.into_iter().enumerate() {
        let x = area.x.saturating_add(u16::try_from(i).unwrap_or(0) * BUTTON_WIDTH);
        if x >= right {
            break;
        }
        let on = header.enabled(button);
        let hovered = on && header.hover == Some(Hover::Button(button));
        let mut style = theme.bg(if hovered {
            Token::SelectedBg
        } else {
            Token::UserMessageBg
        });
        style = style.patch(match (on, hovered) {
            (false, _) => theme.fg(Token::Dim).add_modifier(Modifier::DIM),
            (true, true) => theme.fg(Token::Text),
            (true, false) => theme.fg(Token::Muted),
        });
        if button == Button::Pick && header.picking {
            style = style.add_modifier(Modifier::REVERSED);
        }
        let slot = Rect::new(x, area.y, BUTTON_WIDTH.min(right - x), 1);
        buf.set_style(slot, style);
        let text = if button == Button::Reload && header.loading {
            spinner(look.icons, header.ms, look.low_motion)
        } else {
            glyph(button, look.icons)
        };
        buf.set_stringn(x.saturating_add(1), area.y, text, 1, style);
    }
    let field_x = area.x.saturating_add(FIELD_OFFSET);
    if field_x < right {
        field(Rect::new(field_x, area.y, right - field_x, 1), buf, header, look);
    }
}

/// Draws the URL field into `area`: the line with its cursor while editing, else the URL cut in the middle, else the
/// placeholder.
fn field(area: Rect, buf: &mut Buffer, header: &Header<'_>, look: Look<'_>) {
    let theme = look.theme;
    let hovered = header.hover == Some(Hover::Field);
    let base = theme.bg(if hovered {
        Token::SelectedBg
    } else {
        Token::UserMessageBg
    });
    buf.set_style(area, base);
    // One blank of padding before the text, when the field has room for it.
    let pad = u16::from(area.width > 3);
    let x = area.x + pad;
    let width = usize::from(area.width - pad);
    if let Some(line) = header.editing {
        let (shown, cursor) = line.visible(width);
        let style = base.patch(theme.fg(Token::Accent));
        buf.set_stringn(x, area.y, &shown, width, style);
        let cx = x.saturating_add(u16::try_from(cursor).unwrap_or(u16::MAX));
        if cx < area.right()
            && let Some(cell) = buf.cell_mut((cx, area.y))
        {
            cell.set_style(Style::default().add_modifier(Modifier::REVERSED));
        }
        return;
    }
    let ellipsis = ellipsis(look.icons);
    if header.url.is_empty() {
        let text = truncate_end(PLACEHOLDER, width, ellipsis);
        buf.set_stringn(x, area.y, &text, width, base.patch(theme.fg(Token::Dim)));
    } else {
        let text = truncate_middle(header.url, width, ellipsis);
        buf.set_stringn(x, area.y, &text, width, base.patch(theme.fg(Token::Text)));
    }
}

/// Draws the foot's hint into the one-row `area`, dim and cut with an ellipsis. Three states: the field is being
/// edited, the page has the keys, or neither (the keys are the prompt's, and the hint says how to take them).
pub(super) fn draw_hint(area: Rect, buf: &mut Buffer, keys: Hint, look: Look<'_>) {
    let ascii = look.icons == IconMode::Ascii;
    let hint = match keys {
        Hint::Editing => HINT_EDITING,
        Hint::Page => HINT_PAGE,
        Hint::Prompt => HINT,
    };
    let text = if ascii {
        hint.replace(" · ", " | ").replace("←/→", "left/right")
    } else {
        hint.to_owned()
    };
    let width = usize::from(area.width);
    let text = truncate_end(&text, width, ellipsis(look.icons));
    buf.set_stringn(area.x, area.y, &text, width, look.theme.fg(Token::Dim));
}

/// `text` cut to `width` columns with `ellipsis` at its end.
pub(super) fn truncate_end(text: &str, width: usize, ellipsis: &str) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let room = width.saturating_sub(ellipsis.width());
    let mut out = crate::text::prefix_within(text, room).to_owned();
    if width >= ellipsis.width() {
        out.push_str(ellipsis);
    }
    out
}

/// `text` cut to `width` columns with `ellipsis` in the middle: the start and the end stay (a URL's host and its last
/// path part).
pub(super) fn truncate_middle(text: &str, width: usize, ellipsis: &str) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let room = width.saturating_sub(ellipsis.width());
    if width < ellipsis.width() || room == 0 {
        return truncate_end(text, width, ellipsis);
    }
    let head_room = room.div_ceil(2);
    let tail_room = room - head_room;
    let head = crate::text::prefix_within(text, head_room);
    let tail = crate::text::suffix_within(text, tail_room);
    format!("{head}{ellipsis}{tail}")
}

/// The leading characters of `chars` that fit `room` columns.
fn take_width(chars: impl Iterator<Item = char>, room: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in chars {
        let w = c.width().unwrap_or(0);
        if used + w > room {
            break;
        }
        used += w;
        out.push(c);
    }
    out
}

/// `text` wrapped to lines of at most `width` columns: at spaces, and inside a word longer than a line.
pub(super) fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    if width == 0 {
        return lines;
    }
    let mut line = String::new();
    for word in text.split_whitespace() {
        let mut rest = word;
        while !rest.is_empty() {
            let gap = usize::from(!line.is_empty());
            if line.width() + gap + rest.width() <= width {
                line.push_str(&" ".repeat(gap));
                line.push_str(rest);
                break;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                continue;
            }
            // The word alone is longer than a line: cut it.
            let head = take_width(rest.chars(), width);
            if head.is_empty() {
                // A character wider than the line: nothing fits.
                return lines;
            }
            rest = slice_or_empty(rest, head.len()..);
            lines.push(head);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_keeps_the_ends_of_a_url() {
        assert_eq!(truncate_middle("https://a.test/x", 40, "…"), "https://a.test/x");
        let cut = truncate_middle("https://shop.example.test/checkout/step/2", 20, "…");
        assert_eq!(cut.width(), 20, "{cut:?}");
        assert!(cut.starts_with("https://sh") && cut.ends_with("step/2"), "{cut:?}");
        assert!(cut.contains('…'));
        assert_eq!(truncate_middle("abcdef", 1, "…"), "…");
        assert_eq!(truncate_middle("abcdef", 0, "…"), "");
        assert_eq!(truncate_middle("abcdef", 5, "..."), "a...f");
    }

    #[test]
    fn truncate_end_and_wrap() {
        assert_eq!(truncate_end("Search or type a URL", 8, "…"), "Search …");
        assert_eq!(truncate_end("abc", 3, "…"), "abc");
        assert_eq!(wrap("Opening the browser", 10), vec!["Opening", "the", "browser"]);
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(wrap("x", 0), Vec::<String>::new());
    }

    #[test]
    fn glyphs_follow_the_icon_mode() {
        assert_eq!(glyph(Button::Back, IconMode::Nerd), "\u{F004D}");
        assert_eq!(glyph(Button::Forward, IconMode::Unicode), "→");
        assert_eq!(glyph(Button::Reload, IconMode::Unicode), "r");
        assert_eq!(glyph(Button::Reload, IconMode::Ascii), "r");
        assert_eq!(glyph(Button::Pick, IconMode::Ascii), "+");
        assert_eq!(glyph(Button::Pick, IconMode::Nerd), "⌖");
        assert_eq!(spinner(IconMode::Ascii, 100, false), "/");
        assert_eq!(
            spinner(IconMode::Unicode, 100, true),
            "-",
            "low motion: the first frame"
        );
    }
}

#[cfg(test)]
mod hostile {
    use proptest::prelude::*;
    use spidair_testkit::hostile::{cases, hostile_text};
    use unicode_width::UnicodeWidthStr;

    use super::*;

    proptest! {
        #![proptest_config(cases())]

        /// A title or badge cut at the end or in the middle fits its width, for any text.
        #[test]
        fn cut_titles_fit_the_width(text in hostile_text(), width in 0usize..60, ellipsis in prop::sample::select(vec!["", "…", "..."])) {
            prop_assert!(UnicodeWidthStr::width(truncate_end(&text, width, ellipsis).as_str()) <= width);
            prop_assert!(UnicodeWidthStr::width(truncate_middle(&text, width, ellipsis).as_str()) <= width);
        }

    }
}
