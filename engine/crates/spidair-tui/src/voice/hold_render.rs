//! The look of hold to speak ([`super::hold`]): the button on the prompt's frame, and the sign over the prompt while it records:
//! that it hears you, for how long, how to end it, and the live words; after it, why there are no words.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::hold::{Hold, METER, Phase, Trouble};
use super::strip::quoted;
use crate::boot::glyph::GlyphTier;
use crate::theme::{Theme, Token};

/// The rows of the sign.
pub const ROWS: u16 = 2;
/// The narrowest prompt that gives columns to the button.
pub const MIN_WIDTH: u16 = 40;

/// The microphone in the icon tier `tier`.
#[must_use]
pub fn glyph(tier: GlyphTier) -> &'static str {
    match tier {
        GlyphTier::Nerd => "\u{f130}",
        GlyphTier::Unicode | GlyphTier::Ascii => "mic",
    }
}

/// The columns the button needs on the frame's upper edge where there is no room for its words.
#[must_use]
pub fn least_width(tier: GlyphTier) -> u16 {
    cols(glyph(tier)) + 4
}

/// Paints the button on the right of the frame's upper edge, the first row of `edge`, where nothing else stands: with its words and `key`
/// where there is room, else the microphone alone, as also without a `key`. `None` where not even that fits.
pub fn paint_button(
    edge: Rect,
    buf: &mut Buffer,
    theme: &Theme,
    hold: &Hold,
    (tier, key): (GlyphTier, Option<&str>),
) -> Option<Rect> {
    let mic = glyph(tier);
    let long = key.map(|key| format!(" {mic} hold {key} to speak "));
    [long, Some(format!(" {mic} "))]
        .into_iter()
        .flatten()
        .find_map(|label| {
            let width = cols(&label);
            // The rule goes on for a cell on each side, so it ends before the corner.
            let rule = |x: u16| matches!(buf[(x, edge.y)].symbol(), "─" | "-");
            let x = (edge.x + 1..edge.right())
                .rev()
                .find(|x| (x - 1..=x + width).all(rule))?;
            buf.set_string(x, edge.y, &label, button_style(theme, hold));
            Some(Rect::new(x, edge.y, width, 1))
        })
}

fn button_style(theme: &Theme, hold: &Hold) -> Style {
    match hold.phase() {
        Phase::Starting | Phase::Recording => theme.filled(Token::Accent),
        Phase::Writing => theme.fg(Token::Accent),
        Phase::Idle => theme.fg(Token::Muted),
    }
}

/// How a recording is ended, as the sign says it: the short form for a narrow screen, and the long one.
fn how(hold: &Hold, key: &str) -> [String; 2] {
    let what = if hold.by_button() { "the button" } else { key };
    if hold.ends_on_release() {
        [
            "let go: finish · esc: drop".to_owned(),
            format!("Let go of {what} to finish · esc throws it away"),
        ]
    } else {
        // This terminal has not said yet that it reports a release.
        [
            format!("{key} again: finish · esc: drop"),
            format!("Press {key} again to finish · esc throws it away"),
        ]
    }
}

/// Paints the sign into `area` ([`ROWS`] rows; the first one alone where there is only one), when [`Hold::shows`].
pub fn paint(area: Rect, buf: &mut Buffer, theme: &Theme, hold: &Hold, (tier, key): (GlyphTier, &str)) {
    let sep = if tier == GlyphTier::Ascii { "-" } else { "·" };
    buf.set_style(area, theme.fg(Token::Text));
    let bold = theme.fg(Token::Text).add_modifier(Modifier::BOLD);
    let (dot, title) = match (hold.phase(), hold.trouble()) {
        (Phase::Idle, Some(trouble)) => (Token::Warning, trouble.words().0),
        (Phase::Writing, _) => (Token::Accent, format!("Turning it into text{}", dots(tier))),
        (Phase::Starting, _) => (Token::Muted, format!("Opening the microphone{}", dots(tier))),
        _ => {
            let secs = hold.ms() / 1000;
            (Token::Error, format!("Listening  {}:{:02}", secs / 60, secs % 60))
        }
    };
    let mut line = Line::new(row(area, 0), buf);
    line.put(if tier == GlyphTier::Nerd { "●" } else { "*" }, theme.fg(dot));
    line.put(&format!(" {title}"), bold);
    let hint = match hold.phase() {
        Phase::Starting | Phase::Recording => how(hold, key),
        Phase::Writing => ["esc: drop".to_owned(), "esc throws it away".to_owned()],
        Phase::Idle => <[String; 2]>::default(),
    }
    .map(|h| h.replace('·', sep));
    // How to end it goes before the meter where there is no room for both.
    if hold.phase() == Phase::Recording {
        let room = line.room();
        let beside = room.checked_sub(usize::from(cols(&hint[0])) + 5).filter(|w| *w >= 3);
        let width = beside.unwrap_or(room.saturating_sub(3)).min(METER);
        if beside.is_some() || room < usize::from(cols(&hint[0])) + 3 {
            line.put(&format!("  {}", meter(hold, tier, width)), theme.fg(Token::Accent));
        }
    }
    let told = line.put_right(&hint, theme.fg(Token::Muted));

    // The second row: why nothing is heard, else the words so far, the newest at the end.
    let (text, token) = match (hold.phase(), hold.trouble()) {
        (Phase::Idle, Some(Trouble::TooShort)) => {
            (format!("Hold the button or {key}, speak, then let go."), Token::Muted)
        }
        // Why it ended is the title; what was corrected is not lost under it.
        (Phase::Idle, Some(trouble)) if !hold.was().is_empty() && !matches!(trouble, Trouble::Corrected(_)) => (
            format!("Heard {}: your corrections list changed it.", quoted(hold.was())),
            Token::Muted,
        ),
        (Phase::Idle, Some(trouble)) => (trouble.words().1.to_owned(), Token::Muted),
        (_, Some(trouble)) => {
            let (title, detail) = trouble.words();
            (format!("{title}. {detail}"), Token::Warning)
        }
        (Phase::Writing, None) if hold.waits() => (
            "The speech server does not answer: asking again".to_owned(),
            Token::Warning,
        ),
        _ if !hold.live().is_empty() => (hold.live().to_owned(), Token::Muted),
        (Phase::Recording, None) if !told => (hint[0].clone(), Token::Muted),
        (Phase::Recording, None) => ("Speak now.".to_owned(), Token::Muted),
        _ => (String::new(), Token::Muted),
    };
    let mut line = Line::new(row(area, 1), buf);
    line.put("  ", theme.fg(token));
    let keep_end = hold.trouble().is_none() && !hold.waits();
    let shown = fit(&text, line.room(), keep_end, dots(tier));
    line.put(&shown, theme.fg(token));
}

fn dots(tier: GlyphTier) -> &'static str {
    if tier == GlyphTier::Ascii { "..." } else { "…" }
}

fn row(area: Rect, n: u16) -> Rect {
    let y = area.y + n.min(area.height);
    Rect::new(area.x, y, area.width, area.height.saturating_sub(n).min(1))
}

/// The last levels as bars, the newest at the right, `width` columns of them; the plain tiers have one bar of the last
/// level.
fn meter(hold: &Hold, tier: GlyphTier, width: usize) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let levels = hold.levels();
    if tier == GlyphTier::Nerd {
        let quiet = width.saturating_sub(levels.len());
        let old = levels.len().saturating_sub(width);
        return std::iter::repeat_n(0, quiet)
            .chain(levels.skip(old))
            .map(|level| BARS[usize::from(level.min(100)) * (BARS.len() - 1) / 100])
            .collect();
    }
    let last = usize::from(levels.last().unwrap_or(0).min(100));
    let full = last * width / 100;
    let (on, off) = if tier == GlyphTier::Unicode {
        ("█", "░")
    } else {
        ("#", "-")
    };
    format!("{}{}", on.repeat(full), off.repeat(width - full))
}

/// One row written from the left, with a text at its right end.
struct Line<'a> {
    area: Rect,
    x: u16,
    buf: &'a mut Buffer,
}

impl<'a> Line<'a> {
    fn new(area: Rect, buf: &'a mut Buffer) -> Self {
        Self {
            x: area.x + 1.min(area.width),
            area,
            buf,
        }
    }

    fn room(&self) -> usize {
        if self.area.height == 0 {
            return 0;
        }
        usize::from(self.area.right().saturating_sub(self.x))
    }

    fn put(&mut self, text: &str, style: Style) {
        self.x = self.buf.set_stringn(self.x, self.area.y, text, self.room(), style).0;
    }

    /// The longest of `texts` (shortest first) that fits, at the right end and two columns away from the rest. False when
    /// none does.
    fn put_right(&mut self, texts: &[String; 2], style: Style) -> bool {
        let room = self.room();
        let Some(text) = texts.iter().rev().find(|t| usize::from(cols(t)) + 3 <= room) else {
            return false;
        };
        let x = self.area.right() - 1 - cols(text);
        self.buf.set_string(x, self.area.y, text, style);
        true
    }
}

/// `text` in `room` columns: cut at a word with `mark`, at its start (`keep_end`) or at its end.
fn fit(text: &str, room: usize, keep_end: bool, mark: &str) -> String {
    if text.width() <= room {
        return text.to_owned();
    }
    // A space stands after the mark at the start.
    let room = room.saturating_sub(mark.width() + usize::from(keep_end));
    let mut words: Vec<&str> = text.split(' ').collect();
    while !words.is_empty() && words.iter().map(|w| w.width() + 1).sum::<usize>() > room + 1 {
        if keep_end {
            words.remove(0);
        } else {
            words.pop();
        }
    }
    let words = words.join(" ");
    if keep_end {
        format!("{mark} {words}")
    } else {
        format!("{words}{mark}")
    }
}

fn cols(text: &str) -> u16 {
    u16::try_from(text.width()).unwrap_or(u16::MAX)
}

#[cfg(test)]
#[path = "hold_render_tests.rs"]
mod tests;
