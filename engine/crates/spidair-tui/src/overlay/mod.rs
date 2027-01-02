//! The overlay panels: a centred panel drawn over the chat, which takes the keys until it closes (Node's
//! `panels.ts`: `ctx.ui.custom` with the overlay anchor centre, width 80%, maxHeight 80%, on a surface a little
//! different from the terminal).
//!
//! An [`Overlay`] is one panel: `/model` ([`ModelPanel`]), `/login` ([`LoginPanel`]) or `/import-providers`. `/settings`
//! is a side tab now (see [`crate::panel::side::settings`]). It is a [`Component`] (its body) and a [`Panel`] (title, hint, and what it wants done). The app
//! opens one with [`App::open_overlay`](crate::app::App::open_overlay) (a command answers
//! `CommandOutcome::Overlay`), routes every key to it, forwards what it sends, and drops it when it closes. [`draw`]
//! paints the frame: the surface, the rounded border, the title and hint lines, and the body inside.

pub mod import;
pub mod login;
pub mod login_list;
pub mod mcp;
pub mod model;
pub mod pane;
pub mod resume;
pub mod resume_preview;
mod scrolled;
pub mod skills;
pub mod usage;

pub(crate) mod git_commit;

#[doc(hidden)]
pub mod fixture;

use crossterm::event::{KeyEvent, MouseEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Color, Style};
use ratatui::symbols::border;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use unicode_width::UnicodeWidthStr;

use crate::app::AppCommand;
use crate::boot::glyph::{Depth, colour_depth};
use crate::component::{Component, Handled};
use crate::dialog::{Anchor, OverlayOptions, SizeValue, overlay_rect};
use crate::prompt_frame::icons::Glyphs;
use crate::theme::{Theme, Token};

pub use import::ImportPanel;
pub use login::LoginPanel;
pub use mcp::McpPanel;
pub use model::ModelPanel;
pub use resume::ResumePanel;
pub use skills::SkillsPanel;
pub use usage::UsagePanel;

/// What a panel wants the app to do after a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelOutcome {
    /// The panel closes.
    Close,
    /// The app forwards the command to the host; the panel stays open unless it later returns [`PanelOutcome::Close`].
    Send(AppCommand),
    /// The app forwards the command to the host and the panel closes (one outcome for both: the app takes one per key).
    SendAndClose(AppCommand),
    /// The panel closes and the app runs this slash command line, as typed (the model panel's Ctrl+A opens `/login`).
    RunCommand(&'static str),
}

/// A panel body in an overlay. The body is a [`Component`]; the frame adds the title and hint lines around it.
pub trait Panel: Component {
    /// The title line: the panel's own name.
    fn title(&self) -> String;
    /// The hint line at the bottom: the keys.
    fn hint(&self) -> String;
    /// What the panel wants done since the last call, if anything.
    fn take_outcome(&mut self) -> Option<PanelOutcome>;
    /// The title row's right side: the panel's state (`current: ...`). Empty by default.
    fn title_right(&self) -> String {
        String::new()
    }
    /// The filter typed so far, when the panel has a filter row under the title. `None` (the default) draws no filter
    /// row.
    fn filter_text(&self) -> Option<String> {
        None
    }
    /// The filter row's right side (`7 matches`). `None` by default.
    fn filter_count(&self) -> Option<String> {
        None
    }
    /// The filter as the title row shows it, after the name and a `⌕`: the panels that filter as one types (no `/`
    /// first) put it there instead of on a row of its own. `None` (the default) draws nothing.
    fn title_filter(&self) -> Option<String> {
        None
    }
}

/// One open overlay panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Overlay {
    /// `/model`: the models, grouped by provider.
    Model(ModelPanel),
    /// `/login`: the providers to sign in to.
    Login(LoginPanel),
    /// `/import-providers`: the providers and keys of other harnesses.
    Import(ImportPanel),
    /// `/mcp`: the MCP servers, their state, tools and last error, with enable, reconnect and sign-in.
    Mcp(McpPanel),
    /// `/resume`: the sessions of this folder, of the machine and of sesync, on tabs.
    Resume(ResumePanel),
    /// `/skills`: the session's active skills, and the skill shop, on tabs.
    Skills(SkillsPanel),
    /// `/usage`: the quotas and balances of the connected providers.
    Usage(UsagePanel),
    /// A fixture for tests of the frame and the key routing; not a command's panel.
    #[doc(hidden)]
    Fixture(fixture::FixturePanel),
}

/// Calls the same expression on whichever panel the overlay holds.
macro_rules! each {
    ($overlay:expr, $panel:ident => $body:expr) => {
        match $overlay {
            Overlay::Model($panel) => $body,
            Overlay::Login($panel) => $body,
            Overlay::Import($panel) => $body,
            Overlay::Mcp($panel) => $body,
            Overlay::Resume($panel) => $body,
            Overlay::Skills($panel) => $body,
            Overlay::Usage($panel) => $body,
            Overlay::Fixture($panel) => $body,
        }
    };
}

impl Component for Overlay {
    fn height(&mut self, width: u16) -> u16 {
        each!(self, p => p.height(width))
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        each!(self, p => p.render(area, buf, theme));
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        each!(self, p => p.handle_key(key))
    }

    fn handle_paste(&mut self, text: &str) -> Handled {
        each!(self, p => p.handle_paste(text))
    }

    fn handle_mouse(&mut self, event: MouseEvent) -> Handled {
        each!(self, p => p.handle_mouse(event))
    }

    fn cursor(&self, area: Rect) -> Option<ratatui::layout::Position> {
        each!(self, p => p.cursor(area))
    }
}

impl Panel for Overlay {
    fn title(&self) -> String {
        each!(self, p => p.title())
    }

    fn hint(&self) -> String {
        each!(self, p => p.hint())
    }

    fn take_outcome(&mut self) -> Option<PanelOutcome> {
        each!(self, p => p.take_outcome())
    }

    fn title_right(&self) -> String {
        each!(self, p => p.title_right())
    }

    fn filter_text(&self) -> Option<String> {
        each!(self, p => p.filter_text())
    }

    fn filter_count(&self) -> Option<String> {
        each!(self, p => p.filter_count())
    }

    fn title_filter(&self) -> Option<String> {
        each!(self, p => p.title_filter())
    }
}

/// The frame of a popup in the ascii glyph set.
const ASCII_BORDER: border::Set<'static> = border::Set {
    top_left: "+",
    top_right: "+",
    bottom_left: "+",
    bottom_right: "+",
    vertical_left: "|",
    vertical_right: "|",
    horizontal_top: "-",
    horizontal_bottom: "-",
};

/// The columns a panel takes at least, where the screen has them: two panes side by side need them.
const MIN_WIDTH: i64 = 84;

/// The overlay's placement: centred, 80% of the width and 76% of the height (the mock's `/model` panel; Node's
/// `overlayOptions` caps the height at 80%).
pub fn options() -> OverlayOptions {
    OverlayOptions {
        anchor: Anchor::Center,
        width: Some(SizeValue::Percent { digits: 80, scale: 0 }),
        min_width: Some(MIN_WIDTH),
        max_height: Some(SizeValue::Percent { digits: 76, scale: 0 }),
        ..OverlayOptions::default()
    }
}

/// The surface behind a panel (Node's `surfaceCode`): truecolor `38;42;52`, the 256-colour `236` otherwise, none when
/// the environment has no colour. A `light` theme writes dark text, so its surface is a light grey. `env` reads
/// environment variables.
pub fn surface(env: &dyn Fn(&str) -> Option<String>, light: bool) -> Option<Color> {
    Some(match (colour_depth(env)?, light) {
        (Depth::TrueColor, false) => Color::Rgb(38, 42, 52),
        (Depth::TrueColor, true) => Color::Rgb(244, 245, 249),
        (Depth::Ansi256, false) => Color::Indexed(236),
        (Depth::Ansi256, true) => Color::Indexed(255),
    })
}

/// The panel's rectangle inside `area`: 80% of the width, 76% of the height, centred (see [`options`]). The panel does
/// not change the size: its body fills what the frame leaves (see [`Component::height`] for what it wants). The `/usage`
/// popup is the exception: it is as high as its content.
pub fn frame_rect(panel: &Overlay, area: Rect) -> Rect {
    if let Overlay::Usage(usage) = panel {
        return usage.rect(area);
    }
    overlay_rect(&options(), u16::MAX, area)
}

/// Paints the overlay over `area` of `buf`: clears what is under it, fills it with `surface`, draws the rounded
/// border in the accent border colour, then the title row (name left, state right), the filter row when the panel
/// has one, the body, and the hint row at the bottom, with a rule above the hint and under the title. A frame too low
/// for all of it (a pane of a few rows) keeps the first rows: a row below the frame is not drawn.
pub fn draw(panel: &mut Overlay, area: Rect, buf: &mut Buffer, theme: &Theme, surface: Option<Color>, glyphs: &Glyphs) {
    let rect = frame_rect(panel, area);
    if rect.is_empty() {
        return;
    }
    Clear.render(rect, buf);
    let bg = surface.map_or_else(Style::new, |c| Style::new().bg(c));
    // The `/usage` popup follows the ascii glyph set in its frame too.
    let ascii = matches!(panel, Overlay::Usage(usage) if usage.is_ascii());
    let block = Block::bordered().border_type(BorderType::Rounded);
    let block = if ascii { block.border_set(ASCII_BORDER) } else { block };
    let block = block.border_style(theme.fg(Token::BorderAccent).patch(bg)).style(bg);
    // One blank column inside the border on each side.
    let inner = block.inner(rect).inner(Margin::new(1, 0));
    block.render(rect, buf);
    if inner.is_empty() {
        return;
    }
    let text = theme.fg(Token::Text).patch(bg);
    let quiet = theme.fg(Token::Muted).patch(bg);
    let rule = Line::styled(
        if ascii { "-" } else { "─" }.repeat(usize::from(inner.width)),
        theme.fg(Token::BorderMuted).patch(bg),
    );

    // Title row: the name on the left, the filter after it (`⌕ typed`), the state on the right.
    let mut y = inner.y;
    let mut title = vec![Span::styled(panel.title(), text.bold())];
    if let Some(filter) = panel.title_filter() {
        title.push(Span::styled("  ⌕ ", quiet));
        title.push(Span::styled(filter.clone(), text));
        if !filter.is_empty() {
            title.push(Span::styled(glyphs.edge_bar, theme.fg(Token::Accent).patch(bg)));
        }
    }
    let title = Line::from(title);
    let title_width = title.width();
    buf.set_line(inner.x, y, &title, inner.width);
    let title_y = y;
    y += 1;
    write_row(buf, inner, y, &rule);
    y += 1;

    // Filter row: `filter: text` with a cursor, the count on the right.
    if let Some(filter) = panel.filter_text() {
        let typed = Line::from(vec![
            Span::styled("filter: ", quiet),
            Span::styled(filter, text),
            Span::styled(glyphs.edge_bar, theme.fg(Token::Accent).patch(bg)),
        ]);
        write_row(buf, inner, y, &typed);
        if let Some(count) = panel.filter_count() {
            write_right(buf, inner, y, &Line::styled(count, quiet));
        }
        y += 1;
        write_row(buf, inner, y, &rule);
        y += 1;
    }

    // Hint row at the bottom, a rule above it; the body takes what is between.
    if inner.bottom().saturating_sub(y) < 2 {
        let room = usize::from(inner.width).saturating_sub(title_width + 2);
        let info = crate::text::truncate(&Line::styled(panel.title_right(), quiet), room, "…");
        write_right(buf, inner, title_y, &info);
        return;
    }
    let rule_y = inner.bottom() - 2;
    let body = Rect {
        y,
        height: rule_y - y,
        ..inner
    };
    if !body.is_empty() {
        panel.render(body, buf, theme);
    }
    // After the body: what a panel shows (which rows of how many) is known once it has drawn them. The state gets what
    // the title leaves, and is cut there: it was written over the title on a narrow screen.
    let room = usize::from(inner.width).saturating_sub(title_width + 2);
    let info = crate::text::truncate(&Line::styled(panel.title_right(), quiet), room, "…");
    write_right(buf, inner, title_y, &info);
    // The frame paints its rule and hint last: a body that wants more rows than the frame leaves must not
    // overwrite them.
    buf.set_line(inner.x, rule_y, &rule, inner.width);
    let hint = fit_hint(&panel.hint(), usize::from(inner.width));
    buf.set_line(inner.x, rule_y + 1, &Line::styled(hint, quiet), inner.width);
}

/// The hint as it fits `width` columns. A hint that is too wide keeps as many of its first items as fit and its last
/// (`esc close`) with `...` between, so the way out is never lost. Items are the parts split by ` · `.
fn fit_hint(hint: &str, width: usize) -> String {
    if hint.width() <= width {
        return hint.to_string();
    }
    let items: Vec<&str> = hint.split(" · ").collect();
    if let Some(last) = items.last() {
        for keep in (1..items.len().saturating_sub(1)).rev() {
            let short = format!("{} · ... · {last}", items[..keep].join(" · "));
            if short.width() <= width {
                return short;
            }
        }
        if last.width() <= width {
            return (*last).to_string();
        }
    }
    // Too narrow even for the last item: cut it, keeping the start.
    let mut out = String::new();
    for ch in hint.chars() {
        if out.width() + ch.to_string().width() + 3 > width {
            break;
        }
        out.push(ch);
    }
    format!("{out}...")
}

/// Writes `line` on row `y` of `inner`, when the row is one of its rows.
fn write_row(buf: &mut Buffer, inner: Rect, y: u16, line: &Line<'_>) {
    if y < inner.bottom() {
        buf.set_line(inner.x, y, line, inner.width);
    }
}

/// Writes `line` right-aligned on row `y` of `inner`, when it fits.
fn write_right(buf: &mut Buffer, inner: Rect, y: u16, line: &Line<'_>) {
    let width = u16::try_from(line.width()).unwrap_or(u16::MAX);
    if width == 0 || width > inner.width || y >= inner.bottom() {
        return;
    }
    buf.set_line(inner.right() - width, y, line, width);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::CommandData;
    use crate::prompt_frame::icons::{IconMode, glyphs};

    /// The state on the right gets what the title leaves, two blanks between them, and is cut there.
    #[test]
    fn a_long_state_is_cut_beside_the_title() {
        let stored: Vec<String> = login_list::BASE.iter().map(|entry| entry.label.to_owned()).collect();
        let mut panel = Overlay::Login(LoginPanel::new(&stored, &[]));
        let area = Rect::new(0, 0, 84, 30);
        let mut buf = Buffer::empty(area);
        draw(
            &mut panel,
            area,
            &mut buf,
            &Theme::default(),
            None,
            glyphs(IconMode::Unicode),
        );
        let frame = frame_rect(&panel, area);
        let row: String = (frame.x + 2..frame.right() - 2)
            .map(|x| buf[(x, frame.y + 1)].symbol())
            .collect();
        assert!(
            row.starts_with("Log in  stored: Anthropic") && row.ends_with('…'),
            "{row}"
        );
    }

    fn usage_sample() -> Vec<usage::UsageProvider> {
        vec![usage::UsageProvider {
            label: "Anthropic".into(),
            cached: Some("5m ago".into()),
            windows: vec![usage::UsageRow {
                label: "claude-opus-4-5-thinking".into(),
                percent: 100,
                reset: Some("2d 3h".into()),
                detail: Some("rate-limited".into()),
            }],
            error: Some("HTTP 401".into()),
            ..usage::UsageProvider::default()
        }]
    }

    /// A split pane dragged down to a few rows with a panel open: the frame wrote its rule below the screen, which is a
    /// panic, and the session's screen was gone.
    #[test]
    fn every_panel_draws_in_a_terminal_of_any_size() {
        let mut panels = [
            Overlay::Model(ModelPanel::new(&CommandData::default(), "")),
            Overlay::Login(LoginPanel::new(&[], &[])),
            Overlay::Import(ImportPanel::new()),
            Overlay::Mcp(McpPanel::new()),
            Overlay::Resume(ResumePanel::new("")),
            Overlay::Resume(ResumePanel::sesync()),
            Overlay::Skills(SkillsPanel::new()),
            Overlay::Usage(UsagePanel::new(Vec::new(), false)),
            Overlay::Usage(UsagePanel::new(usage_sample(), true)),
            Overlay::Fixture(fixture::FixturePanel::new()),
        ];
        let sizes = (0..30).flat_map(|height| (0..30).chain([80, 200]).map(move |width| (width, height)));
        for (width, height) in sizes {
            let area = Rect::new(0, 0, width, height);
            for panel in &mut panels {
                let mut buf = Buffer::empty(area);
                draw(
                    panel,
                    area,
                    &mut buf,
                    &Theme::default(),
                    None,
                    glyphs(IconMode::Unicode),
                );
                let _ = panel.cursor(area);
            }
        }
    }
}

#[cfg(test)]
mod hint_tests {
    use super::fit_hint;

    #[test]
    fn a_hint_keeps_the_first_items_that_fit_and_the_way_out() {
        let hint = "↑↓ move · tab pane · enter choose · esc close";
        assert_eq!(fit_hint(hint, 45), hint);
        assert_eq!(fit_hint(hint, 44), "↑↓ move · tab pane · ... · esc close");
        assert_eq!(fit_hint(hint, 36), "↑↓ move · tab pane · ... · esc close");
        assert_eq!(fit_hint(hint, 35), "↑↓ move · ... · esc close");
    }
}
