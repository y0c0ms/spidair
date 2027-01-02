//! The approval question while voice is on: a popup in the middle of the screen, over the chat, in the `/usage` popup's
//! frame (the operator's look, 2 Jan 2027). Top to bottom: the two accepts of a destructive command, what to say, what
//! the voice does and last heard, the command, the time left, and the buttons. A low screen drops the blank rows and then
//! the extras; the command is never dropped: it scrolls (PgUp/PgDn).

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use spidair_approve::voice::{VoicePhase, VoiceStatus};
use unicode_width::UnicodeWidthStr;

use super::{ApprovalDialog, LAST_SECONDS, heard_line};
use crate::theme::{Theme, Token};
use crate::voice::strip::Hearing;

/// The popup's width, as the `/usage` popup's.
const WIDTH: u16 = 84;
/// A screen smaller than this has no room for the popup: the question is asked in the input area instead.
const MIN_SCREEN: (u16, u16) = (30, 10);
/// The seconds a question waits in all, which the countdown's bar is full at.
const ALL_SECONDS: u64 = 60;
/// The held keys' notice (see `App::typed_ahead`).
const HELD: &str = "your typing goes to the prompt";

const ASCII_BORDER: ratatui::symbols::border::Set<'static> = ratatui::symbols::border::Set {
    top_left: "+",
    top_right: "+",
    bottom_left: "+",
    bottom_right: "+",
    vertical_left: "|",
    vertical_right: "|",
    horizontal_top: "-",
    horizontal_bottom: "-",
};

/// How the popup is painted.
pub(crate) struct Paint<'a> {
    pub(crate) theme: &'a Theme,
    /// The panels' surface colour, `None` without colour.
    pub(crate) surface: Option<Color>,
    /// The ascii glyph set.
    pub(crate) ascii: bool,
    /// The typed keys go to the prompt for now.
    pub(crate) held: bool,
}

/// One row of the popup's content.
enum Row {
    Blank,
    /// A line, and the background of the whole row.
    Text(Line<'static>, Option<Token>),
    /// The buttons: the label, the key shown, the choice it picks.
    Buttons(Vec<Button>),
}

/// A button: its label, the key shown, the choice it picks.
type Button = (&'static str, &'static str, usize);

fn paint_line(buf: &mut Buffer, row: Rect, line: &Line<'_>, back: Option<Token>, theme: &Theme) {
    if let Some(back) = back {
        buf.set_style(row, theme.bg(back));
    }
    buf.set_line(row.x, row.y, line, row.width);
}

impl ApprovalDialog {
    /// Whether the question is asked as a popup on a screen of `area`.
    pub(crate) fn pops_up(&self, area: Rect) -> bool {
        self.voice && area.width >= MIN_SCREEN.0 && area.height >= MIN_SCREEN.1
    }

    /// Paints the popup over `area`, the whole screen.
    pub(crate) fn render_popup(&mut self, area: Rect, buf: &mut Buffer, paint: &Paint<'_>) {
        self.popped = true;
        let width = area.width.min(WIDTH);
        // The border and one blank column inside it, on each side.
        let inner_width = width.saturating_sub(4);
        let room = usize::from(area.height.saturating_sub(2));
        let rows = self.popup_rows(inner_width, room, paint);
        let height = u16::try_from(rows.len() + 2).unwrap_or(u16::MAX).min(area.height);
        let rect = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        self.area = rect;
        self.hits.clear();
        Clear.render(rect, buf);
        let theme = paint.theme;
        let bg = paint.surface.map_or_else(Style::new, |c| Style::new().bg(c));
        let accent = theme.fg(Token::BorderAccent).patch(bg);
        let block = Block::bordered().border_type(BorderType::Rounded);
        let block = if paint.ascii {
            block.border_set(ASCII_BORDER)
        } else {
            block
        };
        let title = Span::styled(" Voice approval ", accent.add_modifier(Modifier::BOLD));
        block.border_style(accent).style(bg).title(title).render(rect, buf);
        let x = rect.x + 2;
        for (y, row) in (rect.y + 1..rect.bottom().saturating_sub(1)).zip(rows) {
            match row {
                Row::Blank => {}
                Row::Text(line, back) => paint_line(buf, Rect::new(x, y, inner_width, 1), &line, back, theme),
                Row::Buttons(buttons) => self.paint_buttons(buf, Rect::new(x, y, inner_width, 1), &buttons, theme),
            }
        }
    }

    /// Paints the buttons from the left of `row`, and keeps where each one takes a click.
    fn paint_buttons(&mut self, buf: &mut Buffer, row: Rect, buttons: &[Button], theme: &Theme) {
        let mut at = row.x;
        for &(label, key, choice) in buttons {
            let text = if choice == self.selected {
                theme.fg(Token::Accent).add_modifier(Modifier::BOLD)
            } else {
                theme.fg(Token::Text)
            };
            let back = theme.bg(Token::TabStripBg);
            let line = Line::from(vec![
                Span::styled(format!(" {label} "), text.patch(back)),
                Span::styled(format!("{key} "), theme.fg(Token::Muted).patch(back)),
            ]);
            let cells = u16::try_from(line.width()).unwrap_or(u16::MAX);
            let end = at.saturating_add(cells).min(row.right());
            buf.set_line(at, row.y, &line, end.saturating_sub(at));
            self.hits.push((row.y, at, end, choice));
            at = end.saturating_add(1).min(row.right());
        }
    }

    /// The content in at most `room` rows of `width` cells: all of it, else without blank rows, else without the steps,
    /// the heading and what the command does too. The command takes what is left.
    fn popup_rows(&mut self, width: u16, room: usize, paint: &Paint<'_>) -> Vec<Row> {
        let command = self.command_lines(width.saturating_sub(4), paint.theme);
        for level in 0..2 {
            let fixed = self.fixed_rows(width, level, paint);
            let used = fixed.0.len() + fixed.1.len() + 2;
            if used + command.len() <= room {
                self.chrome.window = None;
                return Self::with_command(fixed, command, level, None);
            }
        }
        let fixed = self.fixed_rows(width, 2, paint);
        // One row of the window says where it is.
        let left = room.saturating_sub(fixed.0.len() + fixed.1.len());
        if command.len() <= left {
            self.chrome.window = None;
            return Self::with_command(fixed, command, 2, None);
        }
        let shown = left.saturating_sub(1).max(1);
        let total = command.len();
        self.chrome.top = self.chrome.top.min(total - shown.min(total));
        self.chrome.window = Some(shown);
        let cut: Vec<_> = command.into_iter().skip(self.chrome.top).take(shown).collect();
        let (first, last) = (self.chrome.top + 1, self.chrome.top + cut.len());
        let mut at = format!("lines {first}-{last} of {total} · PgUp/PgDn");
        if at.width() > usize::from(width) {
            at = format!("{first}-{last}/{total} PgUp/PgDn");
        }
        Self::with_command(fixed, cut, 2, Some(at))
    }

    fn with_command(
        (mut above, below): (Vec<Row>, Vec<Row>),
        command: Vec<Line<'static>>,
        level: u8,
        position: Option<String>,
    ) -> Vec<Row> {
        let band = Some(Token::UserMessageBg);
        // A blank row of the band over and under the command, where there is room for the blank rows.
        let pad = |rows: &mut Vec<Row>| {
            if level == 0 {
                rows.push(Row::Text(Line::default(), band));
            }
        };
        pad(&mut above);
        above.extend(command.into_iter().map(|line| {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(line.spans);
            Row::Text(Line::from(spans).style(line.style), band)
        }));
        pad(&mut above);
        above.extend(position.map(|at| Row::Text(Line::raw(at), None)));
        above.extend(below);
        above
    }

    /// The rows over and under the command at `level` (0: all, 1: no blank rows, 2: the needed ones only).
    fn fixed_rows(&self, width: u16, level: u8, paint: &Paint<'_>) -> (Vec<Row>, Vec<Row>) {
        let theme = paint.theme;
        let muted = theme.fg(Token::Muted);
        let text = |text: String, style: Style| Row::Text(Line::styled(text, style), None);
        let wrapped = |words: &str, style: Style| {
            crate::text::wrap(&Line::raw(words.to_owned()), usize::from(width).max(1))
                .iter()
                .map(|row| Row::Text(Line::styled(row.to_string(), style), None))
                .collect::<Vec<_>>()
        };
        let gap = |rows: &mut Vec<Row>| {
            if level == 0 {
                rows.push(Row::Blank);
            }
        };
        let status = self.status.as_ref();
        let mut above = Vec::new();
        gap(&mut above);
        if level < 2
            && let Some(status) = status.filter(|status| status.two_step)
        {
            above.extend(steps(status.second, width, paint));
            gap(&mut above);
        }
        let band = Some(Token::UserMessageBg);
        if level == 0 {
            above.push(Row::Text(Line::default(), band));
        }
        let (say, short) = what_to_say(status);
        let say = if say.width() + 2 <= usize::from(width) {
            say
        } else {
            short
        };
        above.push(Row::Text(
            Line::styled(format!("  {say}"), theme.fg(Token::Text).add_modifier(Modifier::BOLD)),
            band,
        ));
        if level == 0 {
            above.push(Row::Text(Line::default(), band));
        }
        above.push(live(status, self.hearing, paint));
        if let Some(heard) = status.and_then(|status| status.heard.as_ref()) {
            let mut heard = wrapped(&heard_line(heard), muted);
            heard.truncate(if level < 2 { 3 } else { 2 });
            above.extend(heard);
        }
        gap(&mut above);
        if level < 2 {
            let name = if paint.ascii { "-- Command " } else { "── Command " };
            let fill = usize::from(width).saturating_sub(name.width());
            let line = if paint.ascii { "-" } else { "─" };
            above.push(text(format!("{name}{}", line.repeat(fill)), theme.fg(Token::Dim)));
        }

        let mut below = Vec::new();
        if level < 2
            && let Some(about) = status.filter(|status| status.two_step).map(|status| &status.about)
        {
            below.extend(wrapped(about, muted).into_iter().take(2));
        }
        gap(&mut below);
        if let Some((_, left)) = self.wait {
            below.push(countdown(left, width, paint));
        }
        if paint.held {
            below.push(text(HELD.to_owned(), theme.fg(Token::Warning)));
        } else {
            gap(&mut below);
        }
        below.push(Row::Buttons(self.popup_buttons()));
        gap(&mut below);
        (above, below)
    }

    fn popup_buttons(&self) -> Vec<Button> {
        let mut buttons = vec![("Reject", "esc", self.labels.len() - 1), ("Accept", "a", 0)];
        if self.session {
            buttons.push(("Session", "s", 1));
        }
        buttons
    }

    /// The command (or the diff of an edit) in rows of `width` cells, every line wrapped: it is read to its end.
    fn command_lines(&self, width: u16, theme: &Theme) -> Vec<Line<'static>> {
        let mut rows = self.chrome.rows(width.saturating_add(2));
        if rows.is_empty() {
            return vec![Line::styled(self.chrome.title.clone(), theme.fg(Token::Text))];
        }
        rows.drain(..)
            .map(|row| Line::styled(row.text, theme.fg(row.token)))
            .collect()
    }
}

/// What to do now, and the same in fewer cells.
fn what_to_say(status: Option<&VoiceStatus>) -> (&'static str, &'static str) {
    let Some(status) = status else {
        return ("Wait: the question is being prepared", "Wait");
    };
    match status.phase {
        VoicePhase::Listening if status.second => (r#"Say "accept" again to run it"#, r#"Say "accept" again"#),
        VoicePhase::Listening if status.two_step => (r#"Say "accept" (1 of 2), or "reject""#, r#"Say "accept""#),
        VoicePhase::Listening => (r#"Say "accept" to run it, or "reject""#, r#"Say "accept""#),
        VoicePhase::Reading => ("Wait: the question is being read", "Wait: reading"),
        VoicePhase::ReadingBack => ("Wait: your first accept is read back", "Wait: read-back"),
        VoicePhase::AskingAgain => ("Wait: asking again", "Wait"),
        VoicePhase::GaveUp => ("Answer with the buttons", "Use the buttons"),
    }
}

/// The two accepts as a track: a bar and a name for each, the one asked for now in the accent colour.
fn steps(second: bool, width: u16, paint: &Paint<'_>) -> [Row; 2] {
    let theme = paint.theme;
    let each = usize::from(width.saturating_sub(1) / 2);
    let now = theme.fg(Token::Accent).add_modifier(Modifier::BOLD);
    let other = theme.fg(Token::Muted);
    let (first_style, second_style) = if second { (other, now) } else { (now, other) };
    let bar = if paint.ascii { "=" } else { "━" }.repeat(each);
    let names = if second {
        ["1 First accept · done", "2 Second accept · now"]
    } else {
        ["1 First accept · now", "2 Second accept · next"]
    };
    // A narrow track keeps the numbers and drops the state words.
    let names = names.map(|name| {
        let name = if name.width() > each {
            name.split(" · ").next().unwrap_or(name)
        } else {
            name
        };
        let cut = crate::text::truncate(&Line::raw(name.to_owned()), each, "");
        let text: String = cut.spans.iter().map(|span| span.content.as_ref()).collect();
        let pad = " ".repeat(each.saturating_sub(text.width()));
        format!("{text}{pad}")
    });
    let [first, last] = names;
    [
        Row::Text(
            Line::from(vec![
                Span::styled(bar.clone(), first_style),
                Span::raw(" "),
                Span::styled(bar, second_style),
            ]),
            None,
        ),
        Row::Text(
            Line::from(vec![
                Span::styled(first, first_style),
                Span::raw(" "),
                Span::styled(last, second_style),
            ]),
            None,
        ),
    ]
}

/// The listening strip: a meter, the state and whether speech is taken. The meter says whether speech is heard, not how
/// loud it is: the helper gives no level outside a recording.
fn live(status: Option<&VoiceStatus>, hearing: Option<Hearing>, paint: &Paint<'_>) -> Row {
    let theme = paint.theme;
    let (state, token, deaf) = match (status.map(|status| status.phase), hearing) {
        (Some(VoicePhase::Listening), Some(Hearing::Talking)) => ("Hearing you", Token::Success, false),
        (Some(VoicePhase::Listening), Some(Hearing::Transcribing)) => ("Transcribing", Token::Warning, false),
        (Some(VoicePhase::Listening), None) => ("Listening", Token::Success, false),
        (Some(VoicePhase::GaveUp), _) => ("Voice stopped", Token::Warning, false),
        (None, _) => ("Starting", Token::Warning, true),
        _ => ("Speaking", Token::Accent, true),
    };
    let meter = match (state, paint.ascii) {
        ("Hearing you", false) => "▂▃▅▄▆▇▅▇█▆▄▇",
        ("Hearing you", true) => "::||:|||||:|",
        (_, false) => "▁▁▁▁▁▁▁▁▁▁▁▁",
        (_, true) => "............",
    };
    let colour = theme.fg(token);
    let mut spans = vec![
        Span::styled(meter, colour),
        Span::raw("  "),
        Span::styled(state, colour.add_modifier(Modifier::BOLD)),
    ];
    if deaf {
        spans.push(Span::styled(" · speech is not heard now", theme.fg(Token::Muted)));
    }
    Row::Text(Line::from(spans), None)
}

/// The bar of the time left, and the seconds in words.
fn countdown(left: u64, width: u16, paint: &Paint<'_>) -> Row {
    let theme = paint.theme;
    let token = if left > LAST_SECONDS {
        Token::Accent
    } else {
        Token::Warning
    };
    let mut words = format!("{left} s left · then it is denied");
    if words.width() + 10 > usize::from(width) {
        words = format!("{left} s left");
    }
    let bar = usize::from(width).saturating_sub(words.width() + 2).min(30);
    let full = usize::try_from(left.min(ALL_SECONDS))
        .unwrap_or(0)
        .saturating_mul(bar)
        .div_ceil(usize::try_from(ALL_SECONDS).unwrap_or(1));
    let (filled, empty) = if paint.ascii { ("=", "-") } else { ("━", "─") };
    Row::Text(
        Line::from(vec![
            Span::styled(filled.repeat(full), theme.fg(token)),
            Span::styled(empty.repeat(bar - full), theme.fg(Token::Dim)),
            Span::raw("  "),
            Span::styled(words, theme.fg(Token::Text)),
        ]),
        None,
    )
}

#[cfg(test)]
#[path = "popup_tests.rs"]
mod tests;
