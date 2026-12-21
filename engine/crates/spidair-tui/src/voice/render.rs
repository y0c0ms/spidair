//! Painting the voice panel (layout A, VM-90): the call row with its three controls, the live line (or the speed
//! picker), the agent's text row, and the round button on the prompt line (VM-48).

use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::Speed;
use super::controls::{Controls, Hit};
use super::status::elapsed_text;
use super::strip::{Shade, VoiceStrip};
use crate::boot::glyph::GlyphTier;
use crate::theme::{Theme, Token};

/// The panel's rows: the call row, the live line (or the picker) and the agent's text.
pub const PANEL_ROWS: u16 = 3;
/// The round button's width on the prompt line: " ◯ ".
pub const BUTTON_WIDTH: u16 = 3;

/// The round button's glyph: the mic (an open ring) when voice is off, the square end icon when on (VM-48).
#[must_use]
pub fn round_glyph(on: bool) -> &'static str {
    if on { "■" } else { "◯" }
}

/// The panel's glyphs in one icon tier: the round button's two faces, the call row's separator and the ellipsis. The
/// unicode tier draws only the console repertoire (`spidair-testkit`'s table) and the ascii tier only ASCII.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelGlyphs {
    /// The round button with voice off (the mic).
    pub round_off: &'static str,
    /// The round button with voice on (the end icon).
    pub round_on: &'static str,
    /// The separator between the state and the elapsed time.
    pub dot: &'static str,
    /// The ellipsis of a cut answer.
    pub ellipsis: &'static str,
}

impl PanelGlyphs {
    /// The glyphs of `tier`.
    #[must_use]
    pub fn of(tier: GlyphTier) -> Self {
        match tier {
            GlyphTier::Nerd => Self {
                round_off: round_glyph(false),
                round_on: round_glyph(true),
                dot: "·",
                ellipsis: "…",
            },
            GlyphTier::Unicode => Self {
                round_off: "•",
                round_on: "█",
                dot: "·",
                ellipsis: "…",
            },
            GlyphTier::Ascii => Self {
                round_off: "o",
                round_on: "#",
                dot: "-",
                ellipsis: "...",
            },
        }
    }
}

/// The call row's controls, left to right, without the round button (VM-92, VM-93).
#[must_use]
pub fn call_controls() -> Vec<Hit> {
    vec![Hit::Mute, Hit::Stop, Hit::Speed]
}

/// The label of the mute control: it says what a press does (VM-97).
fn mute_label(muted: bool) -> &'static str {
    if muted { "Unmute mic" } else { "Mute mic" }
}

/// What the panel shows at one instant: the reducer, the controls, the glyphs of the icon tier and the clock.
#[derive(Clone, Copy)]
pub struct View<'a> {
    /// The call, the live line and the answer.
    pub strip: &'a VoiceStrip,
    /// The speed and the picker.
    pub controls: &'a Controls,
    /// The glyphs of the icon tier.
    pub glyphs: PanelGlyphs,
    /// The frame's instant (the elapsed time reads it).
    pub now: Instant,
}

/// Paints the panel into `area` (`PANEL_ROWS` rows, or fewer when the area is shorter) and returns the hit areas it
/// drew.
pub fn paint(area: Rect, buf: &mut Buffer, theme: &Theme, view: View<'_>) -> Vec<(Rect, Hit)> {
    let mut hits = Vec::new();
    let row = |i: u16| Rect::new(area.x, area.y.saturating_add(i), area.width, 1);
    if area.height >= 1 {
        paint_call_row(row(0), buf, theme, view, &mut hits);
    }
    if area.height >= 2 {
        if view.controls.picker_open() {
            paint_picker(row(1), buf, theme, view.controls, &mut hits);
        } else {
            paint_live(row(1), buf, theme, view);
        }
    }
    if area.height >= 3 {
        paint_answer(row(2), buf, theme, view.strip, view.glyphs);
    }
    hits
}

/// Paints the round button into `area` (one row, `BUTTON_WIDTH` columns) and returns its hit area.
pub fn paint_round(area: Rect, buf: &mut Buffer, theme: &Theme, on: bool, glyphs: PanelGlyphs) -> (Rect, Hit) {
    let style = if on {
        Style::default()
            .bg(theme.color(Token::Accent))
            .fg(theme.color(Token::Text))
    } else {
        theme.fg(Token::Muted)
    };
    let text = format!(" {} ", if on { glyphs.round_on } else { glyphs.round_off });
    buf.set_stringn(area.x, area.y, &text, usize::from(area.width), style);
    (area, Hit::Round)
}

/// The call row: "Call  \<status\> · \<elapsed\>" on the left, the three controls on the right.
fn paint_call_row(area: Rect, buf: &mut Buffer, theme: &Theme, view: View<'_>, hits: &mut Vec<(Rect, Hit)>) {
    let (strip, controls, now) = (view.strip, view.controls, view.now);
    let glyphs = view.glyphs;
    let labels: Vec<(Hit, String)> = call_controls()
        .into_iter()
        .filter_map(|hit| {
            let text = match hit {
                Hit::Mute => format!("[{}]", mute_label(strip.muted())),
                Hit::Stop => "[Stop speaking]".to_owned(),
                Hit::Speed => format!("[{}]", controls.speed().label()),
                Hit::Round | Hit::Pick(_) => return None,
            };
            Some((hit, text))
        })
        .collect();
    let gaps = u16::try_from(labels.len().saturating_sub(1)).unwrap_or(0);
    let total: u16 = labels.iter().map(|(_, l)| cols(l)).sum::<u16>() + gaps;
    let x0 = area.x + area.width.saturating_sub(total);
    let mut x = x0;
    for (hit, label) in &labels {
        // A label the panel is too narrow for is cut at the panel's edge, and its hit area with it.
        let w = cols(label).min(area.right().saturating_sub(x));
        if w == 0 {
            break;
        }
        let style = if *hit == Hit::Speed && controls.picker_open() {
            theme.fg(Token::Accent)
        } else {
            theme.fg(Token::Text)
        };
        buf.set_stringn(x, area.y, label, usize::from(w), style);
        hits.push((Rect::new(x, area.y, w, 1), *hit));
        x = x.saturating_add(w + 1);
    }
    let left_room = x0.saturating_sub(area.x).saturating_sub(1);
    let state = if strip.is_on() {
        format!(
            "{} {} {}",
            strip.status(now),
            glyphs.dot,
            elapsed_text(strip.elapsed(now))
        )
    } else {
        strip.status(now)
    };
    let left = format!(" Call  {state}");
    let shown = fit(&left, left_room);
    buf.set_stringn(area.x, area.y, &shown, usize::from(left_room), theme.fg(Token::Text));
}

/// The live line: the notice, the partial or final transcript, or the remote note.
fn paint_live(area: Rect, buf: &mut Buffer, theme: &Theme, view: View<'_>) {
    let (strip, now) = (view.strip, view.now);
    let label = " You   ";
    buf.set_stringn(area.x, area.y, label, usize::from(area.width), theme.fg(Token::Dim));
    let room = area.width.saturating_sub(cols(label));
    let text = strip.live_line(now).unwrap_or_default();
    let style = if strip.has_notice() {
        theme.fg(Token::Error)
    } else {
        theme.fg(Token::Text)
    };
    buf.set_stringn(area.x + cols(label), area.y, fit(&text, room), usize::from(room), style);
}

/// The speed picker in the live line's place: one button per value, the highlighted one reversed.
fn paint_picker(area: Rect, buf: &mut Buffer, theme: &Theme, controls: &Controls, hits: &mut Vec<(Rect, Hit)>) {
    let label = " Speed ";
    buf.set_stringn(area.x, area.y, label, usize::from(area.width), theme.fg(Token::Dim));
    let mut x = area.x + cols(label);
    for value in Speed::PICKER {
        let text = format!("[{}]", value.label());
        let w = cols(&text);
        let mut style = if value == controls.speed() {
            theme.fg(Token::Accent)
        } else {
            theme.fg(Token::Text)
        };
        if value == controls.highlight() {
            style = style.add_modifier(Modifier::REVERSED);
        }
        buf.set_stringn(x, area.y, &text, usize::from(w), style);
        hits.push((Rect::new(x, area.y, w, 1), Hit::Pick(value)));
        x = x.saturating_add(w + 1);
    }
}

/// The agent's text row: the answer's words, spoken ones normal, the rest dim, the mark dim. When the answer is longer
/// than the row, its start goes and the end (where the speech is) stays.
fn paint_answer(area: Rect, buf: &mut Buffer, theme: &Theme, strip: &VoiceStrip, glyphs: PanelGlyphs) {
    let label = " Agent ";
    buf.set_stringn(area.x, area.y, label, usize::from(area.width), theme.fg(Token::Dim));
    let room = usize::from(area.width.saturating_sub(cols(label)));
    let mut parts: Vec<(String, Style)> = Vec::new();
    for seg in strip.answer() {
        let style = match seg.shade {
            Shade::Spoken => theme.fg(Token::Text),
            Shade::Unspoken => theme.fg(Token::Dim),
            Shade::Mark => theme.fg(Token::Warning).add_modifier(Modifier::ITALIC),
        };
        parts.push((seg.text, style));
    }
    // Keep the tail that fits, with a leading ellipsis when something was cut (its columns held back, see `tail_start`).
    let ellipsis = glyphs.ellipsis;
    let ellipsis_w = cols(ellipsis);
    let widths: Vec<usize> = parts.iter().map(|(text, _)| text.width()).collect();
    let start = tail_start(&widths, room, usize::from(ellipsis_w));
    let tail: usize = widths
        .iter()
        .enumerate()
        .skip(start)
        .map(|(i, w)| w + usize::from(i > start))
        .sum();
    let mut x = area.x + cols(label);
    if start > 0 && tail + usize::from(ellipsis_w) <= room {
        buf.set_stringn(x, area.y, ellipsis, usize::from(ellipsis_w), theme.fg(Token::Dim));
        x += ellipsis_w;
    }
    for (i, (text, style)) in parts.iter().enumerate().skip(start) {
        let prefix = if i > start { " " } else { "" };
        let shown = format!("{prefix}{text}");
        let left = area.right().saturating_sub(x);
        buf.set_stringn(x, area.y, &shown, usize::from(left), *style);
        x = x.saturating_add(cols(&shown));
    }
}

/// The first word the agent's row shows: the words from it on fit `room` columns, each after the one before by a space.
/// The ellipsis's columns (`ellipsis_w`) are held back when a word before it is cut. When no word fits beside the
/// ellipsis, the last word stands alone (the row clips it when it is wider than the row).
fn tail_start(widths: &[usize], room: usize, ellipsis_w: usize) -> usize {
    let n = widths.len();
    let mut used = 0;
    let mut start = n;
    for i in (0..n).rev() {
        let need = used + widths[i] + usize::from(start < n);
        let reserve = if i > 0 { ellipsis_w } else { 0 };
        if need + reserve > room {
            break;
        }
        used = need;
        start = i;
    }
    if start == n { n.saturating_sub(1) } else { start }
}

/// The display width of `text` in columns.
fn cols(text: &str) -> u16 {
    u16::try_from(text.width()).unwrap_or(u16::MAX)
}

/// `text` cut to at most `max` columns (on a character boundary).
fn fit(text: &str, max: u16) -> String {
    let mut out = String::new();
    let mut w = 0u16;
    for c in text.chars() {
        let cw = u16::try_from(unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)).unwrap_or(0);
        if w + cw > max {
            break;
        }
        w += cw;
        out.push(c);
    }
    out
}
