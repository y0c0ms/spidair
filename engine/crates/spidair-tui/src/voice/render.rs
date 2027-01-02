//! Painting the voice panel (layout A of the design mock-up, VM-90): the status line over a rounded box, the box's turn
//! line with its three controls, the text of the call (the agent's last spoken reply above the user's own words, both
//! wrapped; operator, 2026-12-22), the speed picker over everything, and the round button on the prompt line (VM-48).
//! The box is as tall as its text needs, up to a share of the screen.

use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use unicode_width::UnicodeWidthStr;

use super::Speed;
use super::VoiceState;
use super::controls::{Controls, Hit};
use super::status::elapsed_text;
use super::strip::{Shade, VoiceStrip};
use crate::boot::glyph::GlyphTier;
use crate::theme::{Theme, Token};

/// The rows of the panel around its text with voice on: the status line, the box's two edges and the turn line.
pub const FRAME_ROWS: u16 = 4;
/// The text rows the panel may take: a third of the screen, never fewer than this.
const MIN_TEXT_ROWS: u16 = 3;
/// The width from which the text rows are labelled "agent" and "you".
const LABELLED_WIDTH: u16 = 36;
/// The labels' column.
const LABEL_COLUMNS: u16 = 6;
/// The rows the panel takes with voice off and a failure notice shown: the status line alone.
pub const NOTICE_ROWS: u16 = 1;
/// The round button's width on the prompt line: `" <mic> "`.
pub const BUTTON_WIDTH: u16 = 3;
/// The narrowest prompt line that shows the mic with voice off (VM-48): narrower screens keep the prompt's columns.
pub const OFF_BUTTON_MIN_WIDTH: u16 = 60;
/// The round button's glyph: a sound wave (Nerd Font `nf-md-waveform`) when voice is off, the square end icon when on
/// (VM-48). The microphone beside it is hold to speak, as in Agent Hub's chat.
#[must_use]
pub fn round_glyph(on: bool) -> &'static str {
    if on { "■" } else { "\u{f147d}" }
}

/// The panel's glyphs in one icon tier: the round button's two faces, the separator, the status dot and the bars of the
/// speaking turn. The unicode tier draws only the console repertoire (`spidair-testkit`'s table) and the ascii tier only
/// ASCII.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelGlyphs {
    /// The round button with voice off (the sound wave).
    pub round_off: &'static str,
    /// The round button with voice on (the end icon).
    pub round_on: &'static str,
    /// The separator between the turn and the elapsed time.
    pub dot: &'static str,
    /// The dot before the status text.
    pub status_dot: &'static str,
    /// The bars of the turn that is the agent's speech.
    pub bars: &'static str,
    /// The icons of the buttons: mic, muted mic, stop, speed. Empty where the tier has none: the words stand alone.
    pub icons: [&'static str; 4],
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
                status_dot: "●",
                bars: "▁▃▅▇",
                icons: ["\u{f036c}", "\u{f036d}", "\u{f0581}", "\u{f04c5}"],
            },
            GlyphTier::Unicode => Self {
                round_off: "•",
                round_on: "█",
                dot: "·",
                status_dot: "•",
                bars: "▄█▄█",
                icons: [""; 4],
            },
            GlyphTier::Ascii => Self {
                round_off: "o",
                round_on: "#",
                dot: "-",
                status_dot: "*",
                bars: "|||",
                icons: [""; 4],
            },
        }
    }
}

/// The controls of the turn line, left to right, without the round button (VM-92, VM-93).
#[must_use]
pub fn call_controls() -> Vec<Hit> {
    vec![Hit::Mute, Hit::Stop, Hit::Speed]
}

/// The labels of the three buttons at one size (0 the longest, 2 the smallest); the mute one says what a press does
/// (VM-97).
fn button_labels(size: usize, muted: bool, speed: &str, icons: [&str; 4]) -> [(Hit, String); 3] {
    let [mic, mic_off, stop, gauge] = icons;
    let mute_icon = if muted { mic_off } else { mic };
    let (mute, stop_word) = match size {
        0 => (if muted { "unmute mic" } else { "mute mic" }, "stop speaking"),
        1 => (if muted { "unmute" } else { "mute" }, "stop"),
        // Icons alone; a tier without them keeps the shortest words.
        _ if !mic.is_empty() => ("", ""),
        _ => (if muted { "unmute" } else { "mic" }, "stop"),
    };
    let chip = |icon: &str, word: &str| {
        let gap = if icon.is_empty() || word.is_empty() { "" } else { " " };
        format!(" {icon}{gap}{word} ")
    };
    [
        (Hit::Mute, chip(mute_icon, mute)),
        (Hit::Stop, chip(stop, stop_word)),
        (Hit::Speed, chip(if size < 2 { gauge } else { "" }, speed)),
    ]
}

/// How a button looks: a filled chip that can be pressed, another fill under the pointer and while held, and dim words
/// without a fill when there is nothing to press it for.
fn button_style(hit: Hit, theme: &Theme, view: View<'_>, enabled: bool) -> Style {
    let controls = view.controls;
    if !enabled {
        theme.fg(Token::Dim)
    } else if controls.pressed() == Some(hit) {
        theme.filled(Token::Text)
    } else if controls.hover() == Some(hit) || (hit == Hit::Speed && controls.picker_open()) {
        theme.filled(Token::Accent)
    } else if hit == Hit::Mute && view.strip.muted() {
        theme.filled(Token::Error)
    } else {
        theme.fg(Token::Text).bg(theme.color(Token::SelectedBg))
    }
}

/// What the panel shows at one instant: the reducer, the controls, the glyphs of the icon tier and the clock.
#[derive(Clone, Copy)]
pub struct View<'a> {
    /// The call, the live words and the answer.
    pub strip: &'a VoiceStrip,
    /// The speed and the picker.
    pub controls: &'a Controls,
    /// The glyphs of the icon tier.
    pub glyphs: PanelGlyphs,
    /// The frame's instant (the elapsed time reads it).
    pub now: Instant,
}

/// The rows the panel wants with voice on, on a screen `width` by `height`: its frame and the rows its text takes.
#[must_use]
pub fn panel_rows(view: View<'_>, theme: &Theme, width: u16, height: u16) -> u16 {
    let max = (height / 3).max(MIN_TEXT_ROWS);
    // Inside the box's edges and its padding.
    let (reply, you) = share_rows(&sections(view, theme, width.saturating_sub(4)), max);
    FRAME_ROWS + (reply + you).max(1)
}

/// Paints the panel into `area` ([`panel_rows`] rows, or fewer when the area is shorter) and returns the hit areas it
/// drew. With voice off only the status line is drawn, and only when a notice shows.
pub fn paint(area: Rect, buf: &mut Buffer, theme: &Theme, view: View<'_>) -> Vec<(Rect, Hit)> {
    let mut hits = Vec::new();
    if area.height == 0 || (!view.strip.is_on() && !view.strip.has_notice()) {
        return hits;
    }
    paint_status(Rect::new(area.x, area.y, area.width, 1), buf, theme, view);
    if view.strip.is_on() && area.height >= 2 {
        let boxed = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
        paint_box(boxed, buf, theme, view, &mut hits);
    }
    hits
}

/// Paints the round button into `area` (one row, `BUTTON_WIDTH` columns) and returns its hit area.
pub fn paint_round(area: Rect, buf: &mut Buffer, theme: &Theme, on: bool, glyphs: PanelGlyphs) -> (Rect, Hit) {
    let style = if on {
        theme.filled(Token::Accent)
    } else {
        theme.fg(Token::Muted)
    };
    let text = format!(" {} ", if on { glyphs.round_on } else { glyphs.round_off });
    buf.set_stringn(area.x, area.y, &text, usize::from(area.width), style);
    (area, Hit::Round)
}

/// The status line: a dot in the state's colour and the state's text, or the failure notice (F13, F16) in error colour.
fn paint_status(area: Rect, buf: &mut Buffer, theme: &Theme, view: View<'_>) {
    let (strip, now) = (view.strip, view.now);
    let (dot, text, text_token) = match (strip.notice(), strip.output_lost()) {
        (Some(notice), _) => (Token::Error, notice.to_owned(), Token::Error),
        (None, Some(device)) if strip.is_on() => (
            Token::Error,
            // What happened first: a narrow screen cuts the device's name, not the news.
            format!("Output device lost, speech paused: {device}"),
            Token::Error,
        ),
        _ => (state_token(strip.state()), strip.status(now), Token::Text),
    };
    let x = area.x.saturating_add(1);
    buf.set_stringn(
        x,
        area.y,
        view.glyphs.status_dot,
        usize::from(area.width),
        theme.fg(dot),
    );
    let text_x = x.saturating_add(cols(view.glyphs.status_dot) + 1);
    let room = area.right().saturating_sub(text_x);
    // A line too long for the screen ends on a mark, not in the middle of a word.
    let shown = if cols(&text) > room {
        format!("{}…", fit(&text, room.saturating_sub(1)).trim_end())
    } else {
        text
    };
    buf.set_stringn(text_x, area.y, shown, usize::from(room), theme.fg(text_token));
}

/// The colour of a state's status dot.
fn state_token(state: VoiceState) -> Token {
    match state {
        VoiceState::Listening => Token::Success,
        VoiceState::Heard | VoiceState::Muted | VoiceState::Off => Token::Muted,
        VoiceState::Thinking | VoiceState::Interrupted => Token::Warning,
        VoiceState::Speaking => Token::Accent,
    }
}

/// The rounded box: the turn line (the speaker, the elapsed time, the controls) over the text rows.
fn paint_box(area: Rect, buf: &mut Buffer, theme: &Theme, view: View<'_>, hits: &mut Vec<(Rect, Hit)>) {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme.fg(Token::Border));
    let inner = block.inner(area);
    block.render(area, buf);
    // One column of padding each side, as the mock's box has.
    let content = Rect::new(
        inner.x.saturating_add(1),
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    );
    if content.height >= 1 {
        paint_turn_line(
            Rect::new(content.x, content.y, content.width, 1),
            buf,
            theme,
            view,
            hits,
        );
    }
    if content.height >= 2 {
        let text = Rect::new(content.x, content.y + 1, content.width, content.height - 1);
        paint_text(text, buf, theme, view);
    }
}

/// The turn line: whose turn it is and the elapsed time on the left, the three controls on the right.
fn paint_turn_line(area: Rect, buf: &mut Buffer, theme: &Theme, view: View<'_>, hits: &mut Vec<(Rect, Hit)>) {
    let (strip, controls, now) = (view.strip, view.controls, view.now);
    let speaking = strip.turn() == VoiceState::Speaking;
    let gutter = gutter(area.width);
    let turn = turn_pieces(strip, view.glyphs, theme, gutter > 0);
    // The longest labels that leave the turn its words.
    let clock_width = cols("  00:00");
    let turn_width: u16 = turn.iter().map(|(text, _)| cols(text)).sum();
    let speed = controls.speed().label();
    let width_of = |labels: &[(Hit, String); 3]| labels.iter().map(|(_, l)| cols(l)).sum::<u16>() + 2;
    // Words come before the clock: icons alone only where the short words do not fit without it either.
    let labels = [(0, clock_width), (1, clock_width), (1, 0)]
        .into_iter()
        .map(|(size, clock)| (button_labels(size, strip.muted(), &speed, view.glyphs.icons), clock))
        .find(|(labels, clock)| width_of(labels) + turn_width + clock + gutter < area.width)
        .map_or_else(
            || button_labels(2, strip.muted(), &speed, view.glyphs.icons),
            |(labels, _)| labels,
        );
    let total = width_of(&labels);
    let x0 = area.x + area.width.saturating_sub(total);
    let mut x = x0;
    for (hit, label) in &labels {
        // A label the line is too narrow for is cut at its edge, and its hit area with it.
        let w = cols(label).min(area.right().saturating_sub(x));
        if w == 0 {
            break;
        }
        let style = button_style(*hit, theme, view, *hit != Hit::Stop || speaking);
        buf.set_stringn(x, area.y, label, usize::from(w), style);
        // Only a speech that is going on has a stop control to press (the mock's disabled button).
        if *hit != Hit::Stop || speaking {
            hits.push((Rect::new(x, area.y, w, 1), *hit));
        }
        x = x.saturating_add(w + 1);
    }
    let left_room = x0.saturating_sub(area.x).saturating_sub(1);
    // Where "you · mic open" would be cut, the state alone says it.
    let short = gutter == 0 && turn.iter().map(|(text, _)| cols(text)).sum::<u16>() > left_room;
    let turn = if short {
        turn_pieces(strip, view.glyphs, theme, true)
    } else {
        turn
    };
    // The speaker is named once, by the label of the text rows: the turn's words stand over the text.
    let mut lx = area.x + gutter.min(left_room);
    let mut used = gutter.min(left_room);
    for (text, style) in turn {
        let room = left_room.saturating_sub(used);
        if room == 0 {
            break;
        }
        let shown = fit(&text, room);
        buf.set_stringn(lx, area.y, &shown, usize::from(room), style);
        let w = cols(&shown);
        lx = lx.saturating_add(w);
        used = used.saturating_add(w);
    }
    let elapsed = if strip.is_on() {
        format!("  {}", elapsed_text(strip.elapsed(now)))
    } else {
        String::new()
    };
    let room = left_room.saturating_sub(used);
    // Whole or not at all: "00:3" is another time.
    if cols(&elapsed) <= room {
        buf.set_stringn(lx, area.y, &elapsed, usize::from(room), theme.fg(Token::Dim));
    }
}

/// The turn line's left part: "mic open", "thinking", "speaking". Where the text rows are not `labelled` it names whose
/// turn it is too: "you · mic open".
fn turn_pieces(strip: &VoiceStrip, glyphs: PanelGlyphs, theme: &Theme, labelled: bool) -> Vec<(String, Style)> {
    let text = theme.fg(Token::Text);
    let dot = glyphs.dot;
    let who = |who: &str, state: &str| {
        let words = if labelled {
            state.to_owned()
        } else {
            format!("{who} {dot} {state}")
        };
        vec![(words, text)]
    };
    match strip.turn() {
        _ if strip.output_lost().is_some() => vec![("speech paused".to_owned(), text)],
        VoiceState::Speaking => vec![
            (glyphs.bars.to_owned(), theme.fg(Token::Accent)),
            (String::from(if labelled { " speaking" } else { " agent" }), text),
        ],
        VoiceState::Thinking => who("agent", "thinking"),
        _ if strip.deaf() => who("you", "not heard"),
        _ if strip.muted() => who("you", "mic muted"),
        _ => who("you", "mic open"),
    }
}

/// The picker, drawn after everything under it (nothing of the panel or of the hold sign may cover a value), right-aligned
/// to `speed`, the speed control: one button per value, the speed in use filled and the highlighted one reversed. A
/// bordered box over the control; where the screen has no room above it, the values alone, ending on the control's row.
/// A screen too narrow for one row of values wraps them.
pub fn paint_picker(speed: Rect, buf: &mut Buffer, theme: &Theme, controls: &Controls, hits: &mut Vec<(Rect, Hit)>) {
    let screen = buf.area;
    // Inside the box's two edges.
    let room = screen.width.saturating_sub(2);
    let mut rows: Vec<Vec<(Speed, String)>> = vec![Vec::new()];
    let (mut used, mut widest) = (0, 0);
    for value in Speed::PICKER {
        let text = format!(" {} ", value.label());
        let w = cols(&text);
        if used > 0 && used + w > room {
            rows.push(Vec::new());
            used = 0;
        }
        used += w;
        widest = widest.max(used);
        if let Some(row) = rows.last_mut() {
            row.push((value, text));
        }
    }
    let lines = u16::try_from(rows.len()).unwrap_or(u16::MAX);
    let boxed = speed.y >= screen.y.saturating_add(lines.saturating_add(2));
    let edge = u16::from(boxed);
    let width = widest.saturating_add(2 * edge).min(screen.width);
    let height = lines.saturating_add(2 * edge);
    let x = speed.right().saturating_sub(width).max(screen.x);
    let y = if boxed {
        speed.y - height
    } else {
        speed.y.saturating_add(1).saturating_sub(height).max(screen.y)
    };
    let rect = Rect::new(x, y, width, height).intersection(screen);
    Clear.render(rect, buf);
    if boxed {
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme.fg(Token::Accent))
            .render(rect, buf);
    }
    for (line, row) in (rect.y.saturating_add(edge)..rect.bottom()).zip(&rows) {
        let mut vx = rect.x.saturating_add(edge);
        for (value, text) in row {
            let w = cols(text).min(rect.right().saturating_sub(vx));
            if w == 0 {
                break;
            }
            let style = if *value == controls.highlight() || controls.hover() == Some(Hit::Pick(*value)) {
                theme.filled(Token::Text)
            } else if *value == controls.speed() {
                theme.filled(Token::Accent)
            } else {
                theme.fg(Token::Text)
            };
            buf.set_stringn(vx, line, text, usize::from(w), style);
            hits.push((Rect::new(vx, line, w, 1), Hit::Pick(*value)));
            vx = vx.saturating_add(w);
        }
    }
}

/// One word of the text rows, with its style.
struct Word {
    text: String,
    style: Style,
}

/// One block of the text rows: its label, its words, the lines they wrap into, and the word the window follows.
struct Section {
    label: &'static str,
    words: Vec<Word>,
    lines: Vec<Vec<usize>>,
    anchor: Option<usize>,
}

impl Section {
    fn new(label: &'static str, (words, anchor): (Vec<Word>, Option<usize>), width: u16) -> Self {
        let lines = wrap(&words, usize::from(width));
        Self {
            label,
            words,
            lines,
            anchor,
        }
    }

    fn rows(&self) -> u16 {
        u16::try_from(self.lines.len()).unwrap_or(u16::MAX)
    }

    /// The first of the `rows` lines shown: the window holds the anchor word, with one line of what comes after it.
    fn window(&self, rows: usize) -> usize {
        let last = self.lines.len().saturating_sub(rows);
        let anchor = self
            .anchor
            .and_then(|a| self.lines.iter().position(|line| line.contains(&a)));
        anchor.map_or(0, |line| (line + 2).saturating_sub(rows).min(last))
    }
}

/// The columns of the labels in text rows `width` wide: none on a narrow screen.
fn gutter(width: u16) -> u16 {
    if width >= LABELLED_WIDTH { LABEL_COLUMNS } else { 0 }
}

/// The two blocks of the text rows of `width` columns: the agent's reply (empty before the first one) and the user's
/// words (or what to do, before the first ones).
fn sections(view: View<'_>, theme: &Theme, width: u16) -> [Section; 2] {
    // The last column is left for the marks of the lines out of sight.
    let room = width.saturating_sub(gutter(width) + 2);
    [
        Section::new("agent", reply_words(view, theme), room),
        Section::new("you", you_words(view, theme), room),
    ]
}

/// The rows each block gets of at most `max`: the user's words have half when both are long, and either takes what the
/// other leaves.
fn share_rows(sections: &[Section; 2], max: u16) -> (u16, u16) {
    let [reply, you] = sections;
    let you_floor = you.rows().min((max / 2).max(1));
    let reply_rows = reply.rows().min(max.saturating_sub(you_floor));
    let you_rows = you.rows().min(max.saturating_sub(reply_rows));
    (reply_rows, you_rows)
}

/// The text rows: the agent's reply above the user's words, each wrapped and labelled. A block too long for its rows
/// shows the part around the word being said (the reply) or the newest words (the user's), with a mark where more is.
fn paint_text(area: Rect, buf: &mut Buffer, theme: &Theme, view: View<'_>) {
    let gutter = gutter(area.width);
    let blocks = sections(view, theme, area.width);
    let (reply_rows, you_rows) = share_rows(&blocks, area.height);
    let mut y = area.y;
    for (section, rows) in blocks.iter().zip([reply_rows, you_rows]) {
        if rows == 0 {
            continue;
        }
        if gutter > 0 {
            buf.set_stringn(area.x, y, section.label, usize::from(gutter), theme.fg(Token::Muted));
        }
        let block = Rect::new(area.x + gutter, y, area.width.saturating_sub(gutter), rows);
        paint_section(block, buf, theme, section);
        y = y.saturating_add(rows);
    }
}

fn paint_section(area: Rect, buf: &mut Buffer, theme: &Theme, section: &Section) {
    let rows = usize::from(area.height);
    let start = section.window(rows);
    for (row, line) in section.lines.iter().skip(start).take(rows).enumerate() {
        let y = area.y + u16::try_from(row).unwrap_or(0);
        let mut x = area.x;
        for (n, &i) in line.iter().enumerate() {
            // The space between two words is not part of the highlight of the word after it.
            if n > 0 {
                buf.set_stringn(x, y, " ", 1, Style::default());
                x = x.saturating_add(1);
            }
            let room = area.right().saturating_sub(x);
            if room == 0 {
                break;
            }
            let text = &section.words[i].text;
            buf.set_stringn(x, y, text, usize::from(room), section.words[i].style);
            x = x.saturating_add(cols(text));
        }
    }
    // A mark at the edge where lines are out of sight.
    let mark = theme.fg(Token::Muted);
    let edge = area.right().saturating_sub(1);
    if start > 0 {
        buf.set_stringn(edge, area.y, "↑", 1, mark);
    }
    if start + rows < section.lines.len() {
        buf.set_stringn(edge, area.bottom().saturating_sub(1), "↓", 1, mark);
    }
}

fn plain_words(text: &str, style: Style) -> Vec<Word> {
    text.split_whitespace()
        .map(|w| Word {
            text: w.to_owned(),
            style,
        })
        .collect()
}

/// The words of the agent's last spoken reply and the one the window follows: spoken words white, the rest dim, the word
/// being said on a highlight; a reply from before the user's last words is dim as a whole.
fn reply_words(view: View<'_>, theme: &Theme) -> (Vec<Word>, Option<usize>) {
    let (strip, now) = (view.strip, view.now);
    let dim = theme.fg(Token::Dim);
    let old = strip.answer_is_old();
    let segments = strip.answer_at(Some(now));
    let speaking = strip.turn() == VoiceState::Speaking;
    let spoken = segments.iter().take_while(|s| s.shade == Shade::Spoken).count();
    let current = (speaking && !old && spoken < segments.len()).then_some(spoken);
    let words: Vec<Word> = segments
        .into_iter()
        .enumerate()
        .map(|(i, seg)| {
            let style = if Some(i) == current {
                theme.fg(Token::Text).bg(theme.color(Token::SelectedBg))
            } else {
                match seg.shade {
                    Shade::Spoken if !old => theme.fg(Token::Text),
                    Shade::Spoken | Shade::Unspoken => dim,
                    Shade::Mark => theme.fg(Token::Warning).add_modifier(Modifier::ITALIC),
                }
            };
            Word { text: seg.text, style }
        })
        .collect();
    // The word being said, else the last one said, keeps its line in the window.
    let anchor = current.or_else(|| spoken.checked_sub(1));
    (words, anchor)
}

/// The words of the user's rows: what is being said or was said, "Working…" after them while the agent works, else what
/// to do. The window follows the newest word.
fn you_words(view: View<'_>, theme: &Theme) -> (Vec<Word>, Option<usize>) {
    let strip = view.strip;
    let dim = theme.fg(Token::Dim);
    let style = if strip.state() == VoiceState::Heard {
        dim
    } else {
        theme.fg(Token::Text)
    };
    let mut words = strip.said().map_or_else(Vec::new, |said| plain_words(&said, style));
    if strip.turn() == VoiceState::Thinking {
        if !words.is_empty() {
            words.extend(plain_words("·", dim));
        }
        words.extend(plain_words("Working…", dim));
    } else if words.is_empty() {
        let idle = if strip.muted() {
            "Mic muted. Unmute it to talk."
        } else if strip.deaf() {
            "Not listening. You can type."
        } else {
            "Listening. Ask anything."
        };
        words = plain_words(idle, dim);
    }
    let last = words.len().checked_sub(1);
    (words, last)
}

/// The words cut into lines of at most `width` columns: each line is the indices of its words.
fn wrap(words: &[Word], width: usize) -> Vec<Vec<usize>> {
    let mut lines: Vec<Vec<usize>> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut used = 0usize;
    for (i, word) in words.iter().enumerate() {
        let w = word.text.width();
        if cur.is_empty() {
            used = w;
        } else if used + 1 + w <= width {
            used += 1 + w;
        } else {
            lines.push(std::mem::take(&mut cur));
            used = w;
        }
        cur.push(i);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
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
