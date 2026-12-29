//! What the Browser tab draws: the page and the line under it, or a card that says what it waits for.

use std::time::Instant;

use ratatui::style::{Modifier, Style};
use spidair_browser_view::PauseReason;
use unicode_width::UnicodeWidthStr as _;

use super::{Buffer, LiveBrowser, Rect, RenderCtx, State, cell_px};
use crate::theme::{Theme, Token};

/// The widest a card's text gets.
const CARD: u16 = 56;
/// The longest step of the agent's that is shown.
const STEP: usize = 120;

/// What a terminal without pictures is told, with those that people have on this system.
const NO_PICTURES: &str = if cfg!(windows) {
    "This terminal cannot show pictures. The browser needs one that can, such as WezTerm or Windows Terminal."
} else {
    "This terminal cannot show pictures. The browser needs one that can, such as Ghostty or kitty."
};

/// A card in the middle of the tab: a heading, a text and a button.
struct Card {
    heading: String,
    text: String,
    button: Option<&'static str>,
}

impl LiveBrowser {
    pub(super) fn draw(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        self.button = Rect::ZERO;
        if area.height < 2 || area.width < 4 {
            self.page = Rect::ZERO;
            return;
        }
        let page = Rect {
            height: area.height - u16::from(self.agent_line),
            ..area
        };
        let cell = cell_px();
        let size = (page.width.saturating_mul(cell.0), page.height.saturating_mul(cell.1));
        if self.want.0 != size {
            self.want = (size, Some(cx.now));
        }
        if self.given == (0, 0) {
            self.fit(cx.now);
        }
        self.cell = cell;
        if self.paint(page, cx.now) {
            self.page = page;
            self.report_moves(true);
            self.live.cover(buf);
            if self.agent_line {
                let row = Rect {
                    y: page.bottom(),
                    height: 1,
                    ..area
                };
                self.status(row, buf, cx);
            }
            return;
        }
        self.page = Rect::ZERO;
        self.over = false;
        let card = self.card(cx.now);
        self.draw_card(&card, area, buf, cx);
    }

    /// Paints the page; false while there is none.
    fn paint(&mut self, page: Rect, now: Instant) -> bool {
        let State::Running(desk) = &self.state else {
            return false;
        };
        desk.watch(true);
        if !self.has_pictures() || self.caps.is_none() || !desk.windows().drawn {
            return false;
        }
        if self.covered && self.live.is_in_cells() {
            return true;
        }
        let desk = std::sync::Arc::clone(desk);
        if self.live.needs_whole(page, self.cell) {
            desk.redraw();
        }
        let (live, cell) = (&mut self.live, self.cell);
        let (width, is_cut) = (u32::from(page.width) * u32::from(cell.0), &mut self.is_cut);
        desk.look(&mut |frame, changed| {
            *is_cut = frame.width() > width;
            live.paint(frame, changed, page, cell, now);
        });
        true
    }

    /// The line under the page, once the agent has used the browser.
    fn status(&mut self, row: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let step = || {
            let step = self.agent.step.as_deref().unwrap_or("working");
            step.chars().filter(|c| !c.is_control()).take(STEP).collect::<String>()
        };
        let (text, token, button) = match (&self.agent.paused, self.agent.driving) {
            (Some(PauseReason::Stop | PauseReason::User), _) => (
                "You have the browser, the agent waits.".to_owned(),
                Token::Warning,
                Some(" Let it go on "),
            ),
            (None, true) => (format!("● Agent: {}", step()), Token::Accent, None),
            (None, false) => ("The agent is not using the browser now.".to_owned(), Token::Dim, None),
        };
        let (end, _) = buf.set_stringn(row.x, row.y, &text, usize::from(row.width), cx.theme.fg(token));
        if let Some(label) = button {
            let width = u16::try_from(label.chars().count()).unwrap_or(0);
            let x = (end + 1).min(row.right().saturating_sub(width)).max(row.x);
            let style = cx.theme.fg(Token::Accent).add_modifier(Modifier::REVERSED);
            self.button = Rect { x, width, ..row }.intersection(row);
            buf.set_stringn(x, row.y, label, usize::from(self.button.width), style);
        }
    }

    /// The panel's foot row while a browser runs: a button that hides the panel and one that closes the browser, each with
    /// its key while there is room, then the way back to the prompt. False without a browser: the panel's own hint.
    pub(super) fn foot(&mut self, row: Rect, buf: &mut Buffer, theme: &Theme) -> bool {
        self.foot = [Rect::ZERO; 2];
        if !self.is_running() {
            return false;
        }
        let buttons = [("Hide", "alt+\\"), ("Close browser", "shift+f6")];
        let width = |with_keys: bool| -> usize {
            let one = |(label, key): &(&str, &str)| label.width() + 2 + if with_keys { key.width() + 1 } else { 0 };
            buttons.iter().map(one).sum::<usize>() + 1
        };
        let with_keys = width(true) <= usize::from(row.width);
        let mut x = row.x;
        for (i, (label, key)) in buttons.into_iter().enumerate() {
            let start = x;
            let room = |x: u16| usize::from(row.right().saturating_sub(x));
            (x, _) = buf.set_stringn(x, row.y, format!(" {label} "), room(x), theme.fg(Token::Text));
            if with_keys {
                (x, _) = buf.set_stringn(x, row.y, format!("{key} "), room(x), theme.fg(Token::Dim));
            }
            self.foot[i] = Rect::new(start, row.y, x - start, 1);
            buf.set_style(self.foot[i], theme.bg(Token::SelectedBg));
            x = (x + 1).min(row.right());
        }
        let hint = if self.is_cut {
            "page is cut: drag edge"
        } else if self.keys {
            "ctrl+\\ to prompt"
        } else {
            "click: type in the page"
        };
        let at = x + 1;
        if hint.width() <= usize::from(row.right().saturating_sub(at)) {
            buf.set_stringn(at, row.y, hint, hint.width(), theme.fg(Token::Dim));
        }
        true
    }

    fn card(&self, now: Instant) -> Card {
        let card = |heading: &str, text: String, button| Card {
            heading: heading.to_owned(),
            text,
            button,
        };
        if !self.can_show() {
            let text = match &self.url {
                Some(url) => format!("The page that is open now:\n{url}"),
                None => "Nothing is open now.".to_owned(),
            };
            let heading = if self.has_display {
                NO_PICTURES
            } else {
                "The live browser does not work on this system yet."
            };
            return card(
                heading,
                text,
                self.url.is_some().then_some(" Open the page in my browser "),
            );
        }
        match &self.state {
            State::Closed { again: false } => card(
                "A real browser, here",
                "Chromium with its own tabs, address bar, menus and sign-ins. The agent uses the same one.".to_owned(),
                Some(" Open the browser "),
            ),
            State::Closed { again: true } => card(
                "The browser is closed",
                "Your tabs and sign-ins are kept.".to_owned(),
                Some(" Open it again "),
            ),
            State::Failed(why) => card("The browser did not start", why.clone(), Some(" Try again ")),
            State::Starting(since) => {
                let seconds = now.saturating_duration_since(*since).as_secs();
                let text = if seconds < 2 {
                    "This takes a moment.".to_owned()
                } else {
                    format!("Waiting for Chromium, {seconds} s.")
                };
                card("The browser starts", text, None)
            }
            State::Running(_) => card("The browser runs", "Waiting for its first page.".to_owned(), None),
        }
    }

    fn draw_card(&mut self, card: &Card, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let width = area.width.saturating_sub(4).clamp(1, CARD);
        let x = area.x + (area.width - width) / 2;
        let head = wrap(&card.heading, usize::from(width));
        let body = wrap(&card.text, usize::from(width));
        let height = |lines: usize| u16::try_from(lines).unwrap_or(u16::MAX);
        let all = height(head.len() + body.len() + 4);
        let mut y = area.y + area.height.saturating_sub(all) / 3;
        let mut centred = |text: &str, y: u16, style: Style| {
            if y < area.bottom() {
                let wide = u16::try_from(text.width()).unwrap_or(width).min(width);
                buf.set_stringn(x + (width - wide) / 2, y, text, usize::from(width), style);
            }
        };
        let blank = String::new();
        let bold = cx.theme.fg(Token::Text).add_modifier(Modifier::BOLD);
        let dim = cx.theme.fg(Token::Dim);
        let rows = head
            .iter()
            .map(|line| (line, bold))
            .chain(std::iter::once((&blank, dim)));
        for (line, style) in rows.chain(body.iter().map(|line| (line, dim))) {
            centred(line, y, style);
            y = y.saturating_add(1);
        }
        y = y.saturating_add(1);
        let Some(label) = card.button else { return };
        if y >= area.bottom() {
            return;
        }
        centred(label, y, cx.theme.fg(Token::Accent).add_modifier(Modifier::REVERSED));
        // F6 works wherever the keys are; Enter does too while this tab has them.
        centred("f6", y.saturating_add(1), dim);
        let wide = u16::try_from(label.width()).unwrap_or(width).min(width);
        self.button = Rect::new(x + (width - wide) / 2, y, wide, 1);
    }
}

/// `text` in lines of at most `width` columns, broken between words; a longer word (an address) is cut.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let mut word = word.to_owned();
            if !line.is_empty() && line.width() + 1 + word.width() > width {
                out.push(std::mem::take(&mut line));
            }
            while word.width() > width.max(1) {
                let cut = word.char_indices().nth(width.max(1)).map_or(word.len(), |(at, _)| at);
                let rest = word.split_off(cut);
                out.push(std::mem::replace(&mut word, rest));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(&word);
        }
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_broken_between_words_and_an_address_is_cut() {
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("one two", 7), ["one two"], "it just fits");
        assert_eq!(wrap("one two", 6), ["one", "two"]);
        assert_eq!(wrap("a seven77", 8), ["a", "seven77"], "the space counts");
        assert_eq!(wrap("address8", 8), ["address8"]);
        assert_eq!(
            wrap("see\nhttps://a.test/page", 8),
            ["see", "https://", "a.test/p", "age"]
        );
    }
}
