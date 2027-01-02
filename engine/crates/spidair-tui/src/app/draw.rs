//! The screen layout and painting: the prompt frame, `draw` (the rows, the side column and the cursor) and the
//! row and column splits behind it.

use crate::prompt_frame::icons::IconMode;
use std::collections::VecDeque;
use std::time::Instant;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

use super::{App, Reply};
use crate::boot::glyph::GlyphTier;
use crate::commands::shell_line;
use crate::component::Component;
use crate::dialog::ApprovalPaint;
use crate::dialog::Dialog;
use crate::editor::Editor;
use crate::panel::side::live_browser::LiveBrowser;
use crate::panel::side::{RenderCtx, SidePanel};
use crate::panel::tabs;
use crate::theme::{Theme, Token};

impl App {
    /// The prompt frame is the editor's borders; it replaces the footer's two default lines. Also sizes the editor
    /// to at most 30% of the screen height, at least 5 rows. While another box has the keys the frame is dimmed and its
    /// top border names the owner on the left (`keys: editor`, `keys: side panel · Git`), with the esc hint on the right
    /// (see [`crate::prompt_frame::ESC_HINT`]), and the prompt's cursor is not drawn (see [`App::draw`]): the operator
    /// sees which box the next key goes to.
    fn sync_prompt_frame(&mut self, area: Rect) {
        // With something new below, the button at the foot of the chat says how to get there. A plan is a document read from
        // its start: it has no newest end to go back to.
        let shown = self.shown_transcript();
        let scrolled_up = matches!(self.tabs.current(), tabs::Current::Agent | tabs::Current::Run(_))
            && !shown.is_at_bottom()
            && !shown.has_news();
        self.frame_width = area.width;
        let owner = self.key_owner();
        let elsewhere = owner.is_some();
        self.prompt.set_keys_owner(owner);
        let browser = self.side.view::<LiveBrowser>().is_some_and(LiveBrowser::has_keys);
        self.prompt
            .set_in_browser(browser && self.side.focused() && self.side.current_id() == Some("browser"));
        let feedback = self.plan_feedback();
        self.prompt.set_feedback(feedback);
        // A plan's feedback is always text for the model.
        self.editor.set_takes_shell(!feedback);
        self.prompt.set_shell(
            self.editor
                .is_shell_line()
                .then(|| shell_line(&self.editor.text()).hidden),
        );
        self.editor
            .set_border_token(if elsewhere { Token::Muted } else { Token::Border });
        let footer = self.prompt_footer();
        let borders = self.prompt.borders(&footer, scrolled_up, self.prompt_width(area.width));
        let mut frame = self.prompt.editor_frame(borders);
        if self.hold_button_shown(area.width) {
            let least = crate::voice::hold_render::least_width(self.glyph_tier);
            frame.keep_free(self.prompt_width(area.width), least);
        }
        self.editor.set_frame(Some(frame));
        self.footer.set_native(self.editor.hides_footer());
        self.editor.set_max_rows((area.height * 3 / 10).max(5));
    }

    /// The columns the prompt's editor and frame get of `width`: the round button's columns are taken off them while the
    /// round button is shown, so the text never runs under the button and the frame's right border stays visible.
    pub(super) fn prompt_width(&self, width: u16) -> u16 {
        if self.round_button_shown(width) {
            width.saturating_sub(crate::voice::render::BUTTON_WIDTH)
        } else {
            width
        }
    }

    /// Whether the prompt line is shown: the editor is the prompt area (no dialog, or one that takes the editor). The
    /// round button is on the prompt line only then (VM-48: the voice on/off control, the mic or the square).
    pub(super) fn prompt_line_shown(&self) -> bool {
        self.dialogs.front().is_none_or(|(dialog, _)| dialog.uses_editor())
    }

    /// Whether the round button is drawn on a screen `width` columns wide: the prompt line is shown, and voice is on (the
    /// square) or off with the voice endpoints set on a prompt line of at least `OFF_BUTTON_MIN_WIDTH` columns (the mic).
    /// Otherwise nothing of voice is drawn on the prompt line (VM-48).
    pub(super) fn round_button_shown(&self, width: u16) -> bool {
        self.prompt_line_shown()
            && (self.voice.strip.is_on()
                || (self.voice.configured && width >= crate::voice::render::OFF_BUTTON_MIN_WIDTH))
    }

    /// The instant a frame is painted at: the wall clock, or the one a test fixed (see [`App::fix_draw_clock`]).
    fn paint_now(&self) -> Instant {
        self.draw_clock.unwrap_or_else(Instant::now)
    }

    /// Lays out and paints the whole screen into `frame`, places the cursor, and clears the dirty flag.
    #[expect(
        clippy::too_many_lines,
        reason = "one pass over the screen's rows; the voice panel adds its own row split"
    )]
    pub fn draw(&mut self, frame: &mut Frame<'_>) {
        self.sync_plan();
        self.place_usage(Instant::now());
        self.dirty = false;
        let (area, width) = (frame.area(), frame.area().width);
        self.sync_prompt_frame(area);
        let popup = self.popup_shown(area);
        let (side, main_width) = self.layout_columns(width, popup);
        let mut left = area.height;
        let mut take = |want: u16| {
            let got = want.min(left);
            left -= got;
            got
        };
        // Space goes to the input first, then the command list, the footer, the chrome around the editor, the header;
        // the transcript gets the rest.
        let prompt_width = self.prompt_width(width);
        let input_rows = take(match self.dialogs.front_mut() {
            Some((dialog, _)) if !dialog.uses_editor() && !popup => dialog.height(width),
            _ => self.editor.height(prompt_width),
        });
        // The command list stays out of the way of a dialog. One of the two at most: a `/name` and an `@` token are not
        // the same word, and if both were open they would share these rows.
        let completion_want = if self.dialogs.is_empty() {
            self.completion.height(width).max(self.mentions.height(width))
        } else {
            0
        };
        let completion = take(completion_want);
        // The voice panel's box ends where the chat's text does: the scrollbar's column and the side column (or its rail)
        // stay beside it (operator, 2027-01-01). A takeover has no chat, and without the box (voice off: a notice or the
        // sign of hold to speak) nothing is beside it: both are as wide as the prompt.
        let boxed = self.voice.strip.is_on();
        let voice_width = if !boxed || self.side.takes_over() {
            prompt_width
        } else {
            prompt_width.min(main_width.saturating_sub(1))
        };
        let voice = take(self.voice_height(voice_width, area.height));
        let footer = take(self.footer.height(width));
        let above = take(self.widgets.height_above(main_width));
        let below = take(self.widgets.height_below(width));
        let header = take(self.widgets.header_height());
        let mut rows = Rows { area, y: area.y };
        let header = rows.next(header);
        let body = rows.next(left);
        let in_main_column = |r: Rect| Rect::new(r.x, r.y, main_width, r.height);
        let above = in_main_column(rows.next(above));
        let completion = rows.next(completion);
        let voice_rows = rows.next(voice);
        let voice_panel = Rect::new(voice_rows.x, voice_rows.y, voice_width, voice_rows.height);
        let (prompt, below, footer) = (rows.next(input_rows), rows.next(below), rows.next(footer));
        // The editor keeps the columns the round button takes at the prompt line's right end.
        let input = Rect::new(prompt.x, prompt.y, prompt_width, prompt.height);
        let (main, mut side_column) = split_side(body, side, self.side.takes_over());
        // The side column goes on down beside the panel, unless the command list, which takes the whole width, is between.
        if let Some(column) = side_column.as_mut()
            && boxed
            && voice > 0
            && completion.height == 0
            && !self.side.takes_over()
        {
            column.height = voice_rows.bottom().saturating_sub(column.y);
        }
        // The tab strip is the main area's own top row (the side column keeps its full height): it shows once a second
        // main view has ever been opened in the session, and then never hides, so the layout does not jump.
        let strip = u16::from(self.tabs.strip_shown() && main.height > 0 && main.width > 0);
        let (strip_row, find_area, transcript) = split_main(main, strip, self.find.is_some());
        self.find_area = find_area;
        let side_column = side_column.unwrap_or_default();
        self.side_area = side_column;
        self.set_diagram_caps(width);
        self.transcript_area = transcript;
        let buf = frame.buffer_mut();
        self.widgets.render_header(header, buf);
        self.draw_tab_strip(strip_row, buf);
        self.paint_main(transcript, buf);
        let find_cursor = (find_area.height > 0).then(|| self.draw_find(find_area, buf)).flatten();
        self.find_drawn();
        // The collapsed rail stacks the main area's views at its bottom (once a second one has been opened, as the tab
        // strip does), and a click on one of those icons switches the view as the strip's click does.
        let mut slots = self.tabs.items(&self.edit);
        let current = self.tabs.current_index(&slots);
        if !self.tabs.strip_shown() {
            slots.clear();
        }
        self.side.set_main_views(slots, current);
        let theme = &self.theme;
        if side_column.width > 0 {
            self.side
                .set_dragging(matches!(self.side_drag, super::side::DividerDrag::Dragging(_)));
            self.side.render(side_column, buf, theme, self.paint_now());
        }
        self.panel_text.capture(buf, side_column);
        self.paint_selection(buf);
        self.widgets.render_above(above, buf, theme);
        if self.completion.is_open() {
            self.completion.render(completion, buf, theme);
        } else {
            self.mentions.render(completion, buf, theme);
        }
        self.widgets.render_below(below, buf, theme);
        self.footer.render(footer, buf, theme);
        self.input_area = input;
        let now = self.paint_now();
        let held = self.typing_held_until(now).is_some();
        // Under the popup (see `paint_popup`) the prompt stays, without its caret.
        let cursor = if popup {
            self.editor.render(input, buf, theme);
            None
        } else {
            Self::paint_input(&mut self.dialogs, &mut self.editor, input, buf, theme, held)
        };
        let round = self.round_button_shown(width);
        // With voice on, the sign of hold to speak covers the panel's status line and has a row of its own over it.
        let signed = u16::from(self.voice.strip.is_on() && self.voice.hold.shows()).min(voice_panel.height);
        let under_sign = Rect::new(
            voice_panel.x,
            voice_panel.y + signed,
            voice_panel.width,
            voice_panel.height - signed,
        );
        Self::paint_voice(
            &mut self.voice,
            (under_sign, prompt),
            buf,
            theme,
            now,
            (round, self.glyph_tier),
        );
        self.paint_hold((voice_panel, input), width, buf);
        // The input is painted last of the panes, so a text selection over the prompt is highlighted after it.
        self.paint_prompt_selection(buf);
        self.paint_speed_picker(voice_panel, buf);
        if popup {
            self.paint_popup(area, buf, held);
        }
        let theme = &self.theme;
        // The overlay goes over the whole frame; the cursor stays hidden under it. A side view's box (the Git tab's
        // commit box) goes over everything the same way, and only while the column is on screen.
        let overlay_open = Self::paint_overlay(
            &mut self.overlay,
            self.overlay_fade.steps(),
            self.prompt.glyphs(),
            area,
            buf,
            theme,
        );
        let cx = self.render_ctx(theme);
        let boxed = Self::paint_side_box(&mut self.side, side_column, area, buf, &cx);
        // The front approval is in front only when its dialog was drawn uncovered (an overlay or a side box is over it).
        self.sync_front((popup || input.height > 0) && !(overlay_open || boxed), now);
        // The prompt's cursor is only drawn while the prompt has the keys: a caret blinking in a box that types
        // nothing is the clearest sign of where the next key does *not* go (see `sync_prompt_frame`).
        // While the find bar is open, the caret is in its query field, not in the prompt.
        let keys_elsewhere = find_cursor.is_none() && self.side.focused();
        let cursor = find_cursor.or(cursor);
        Self::place_cursor(frame, cursor, area, popup || overlay_open || boxed || keys_elsewhere);
        self.hide_side_images_unless_shown();
    }

    /// The side column's width on a screen `width` columns wide (`None` when no column is drawn), and the transcript's
    /// width beside it: the band above the editor is that wide, and the queue is laid out for it (see
    /// [`App::sync_queue`]). The column is drawn when a view has something to show, and only as wide as the screen
    /// allows: below `RUNS_MIN_WIDTH` the panel does not fit and the rail shows instead, or the column takes the whole
    /// body over once the operator expanded it (see [`SidePanel::takes_over`]); below `RAIL_MIN_WIDTH` nothing else
    /// does. A centred overlay takes the whole width: the rail steps aside while one is open, so the panel is centred on
    /// the screen and never squeezed by the column behind.
    fn layout_columns(&mut self, width: u16, popup: bool) -> (Option<u16>, u16) {
        self.sync_narrow(width);
        let takeover = self.side.takes_over();
        let fits = width >= RAIL_MIN_WIDTH || takeover;
        let side = (fits && self.side_wanted() && !self.overlay_open() && !popup).then(|| {
            if takeover {
                width
            } else {
                self.side.width(width, self.panel.max_width_pct)
            }
        });
        // A takeover replaces the chat, not the band above the prompt: that band keeps the whole width.
        let main_width = if takeover {
            width
        } else {
            width.saturating_sub(side.unwrap_or(0))
        };
        self.sync_queue(main_width, self.prompt.stop_armed());
        // The running calls of the transcript carry the same stop hint (see `Transcript::set_stop_armed`).
        self.transcript.set_stop_armed(self.prompt.stop_armed());
        (side, main_width)
    }

    /// Tells the side panel whether the screen is narrower than it needs (`RUNS_MIN_WIDTH`), or whether the welcome
    /// screen holds its saved layout back (`welcome_holds_the_rail`): the rail shows, or the column takes the body over
    /// once the operator expanded it.
    fn sync_narrow(&mut self, body_width: u16) {
        let narrow = body_width < RUNS_MIN_WIDTH;
        let welcome = self.welcome_holds_the_rail();
        self.side.set_narrow(narrow || welcome);
    }

    /// Whether the welcome screen (a new session's empty transcript) holds a column a saved layout restored as the rail:
    /// a new session opens collapsed whatever the saved layout says, so the welcome keeps the width. The saved layout is
    /// untouched and the column comes back with the first message; a key or a click that asks for it
    /// ([`SidePanel::open_by_restore`] false) opens it while the welcome still shows.
    fn welcome_holds_the_rail(&self) -> bool {
        self.welcome_shows() && !self.side.focused() && !self.side.collapsed() && self.side.open_by_restore()
    }

    /// Whether the welcome screen shows: the Agent tab is current and its transcript is empty (no conversation open).
    pub(super) fn welcome_shows(&self) -> bool {
        self.transcript.is_empty() && matches!(self.tabs.current(), tabs::Current::Agent)
    }

    /// Paints the main area's view — the edit pane, a run's transcript or the Agent's — into `area`: the one whose tab
    /// is on takes it, and the others keep their scroll (and their buffers), so browsing a file does not move the
    /// conversation the agent keeps writing below it.
    fn paint_main(&mut self, area: Rect, buf: &mut Buffer) {
        let now = self.paint_now();
        let theme = &self.theme;
        match self.tabs.current().clone() {
            tabs::Current::File(_) => self.edit.render(area, buf, theme, now),
            tabs::Current::Run(id) => self.paint_run(&id, area, buf),
            tabs::Current::Plan => {
                if let Some(plan) = self.plan_view.as_mut() {
                    plan.render(area, buf, theme);
                }
            }
            tabs::Current::Agent => {
                self.transcript.render(area, buf, theme);
                // The welcome is not drawn behind an open panel: its art would show around the panel's edges.
                let empty = self.transcript.is_empty() && !self.overlay_open();
                self.first_frame.draw_if_empty(buf, area, empty);
            }
        }
        // The transcript may have turned history into blocks while it drew: the selection follows its rows.
        self.sync_selection();
    }

    /// Draws the main area's tab strip into `area` (one row, or none) and keeps its click rectangles for
    /// [`App::tabs_mouse`].
    fn draw_tab_strip(&mut self, area: Rect, buf: &mut Buffer) {
        self.tabs_area = area;
        if area.height == 0 {
            self.tabs.clear_hits();
            return;
        }
        let mode = self.side.icon_mode();
        self.tabs.render(area, buf, &self.theme, mode, &self.edit);
    }

    /// Paints the current side view's box over the whole screen (the Git tab's commit box), once everything else is
    /// drawn. True when a box was drawn, so the cursor stays hidden. Nothing while the side column is not on screen: a
    /// box with no view behind it is not a screen the operator can act on.
    fn paint_side_box(side: &mut SidePanel, column: Rect, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) -> bool {
        if column.width == 0 {
            return false;
        }
        let Some(box_) = side.overlay() else {
            return false;
        };
        box_.render(area, buf, cx);
        true
    }

    /// What the frame's boxes are painted with: the theme, the motion setting and the frame's instant.
    fn render_ctx<'a>(&self, theme: &'a Theme) -> RenderCtx<'a> {
        RenderCtx {
            theme,
            low_motion: self.panel.low_motion,
            now: self.paint_now(),
            icons: IconMode::Unicode,
        }
    }

    /// Places the prompt's caret at `cursor` when there is one on screen and `hidden` is false (another box has the
    /// keys, or a box is over the prompt): a caret that blinks in a box which types nothing says the wrong thing.
    fn place_cursor(frame: &mut Frame<'_>, cursor: Option<Position>, area: Rect, hidden: bool) {
        if let Some(pos) = cursor.filter(|&p| area.contains(p)).filter(|_| !hidden) {
            frame.set_cursor_position(pos);
        }
    }

    /// Whether the front question is asked as a popup on a screen of `area` (an approval while voice is on).
    fn popup_shown(&self, area: Rect) -> bool {
        matches!(self.dialogs.front(), Some((Dialog::Approval(question), _)) if question.pops_up(area))
    }

    /// Paints the front question's popup over the screen.
    fn paint_popup(&mut self, area: Rect, buf: &mut Buffer, held: bool) {
        let theme = &self.theme;
        let paint = ApprovalPaint {
            theme,
            surface: crate::overlay::surface(&|key: &str| std::env::var(key).ok(), theme.light),
            ascii: self.glyph_tier == GlyphTier::Ascii,
            held,
        };
        if let Some((Dialog::Approval(question), _)) = self.dialogs.front_mut() {
            question.render_popup(area, buf, &paint);
        }
    }

    /// Paints the input area (the front dialog, or the editor) and returns where the cursor goes. `held`: the typed keys go
    /// to the prompt for now, and the dialog says so in place of its keys (see [`App::typed_ahead`]).
    fn paint_input(
        dialogs: &mut VecDeque<(Dialog, Reply)>,
        editor: &mut Editor,
        input: Rect,
        buf: &mut Buffer,
        theme: &Theme,
        held: bool,
    ) -> Option<Position> {
        match dialogs.front_mut() {
            Some((dialog, _)) if !dialog.uses_editor() => {
                dialog.render(input, buf, theme);
                if held {
                    dialog.render_typing_hold(input, buf, theme);
                }
                dialog.cursor(input)
            }
            _ => {
                editor.render(input, buf, theme);
                editor.cursor(input)
            }
        }
    }
}

/// Narrower screens show the side panel as its icon rail, and an expanded one takes the body over.
const RUNS_MIN_WIDTH: u16 = 80;
/// Narrower screens draw no rail: below this body width even its few columns leave the chat nothing (a takeover still
/// shows, the operator asked for it). A phone at about 48 columns has no Alt key, so its rail is the way to a tab.
pub(super) const RAIL_MIN_WIDTH: u16 = 30;

/// Splits the main area into the tab strip's row, the find bar's row while one is open, and the view under them.
fn split_main(main: Rect, strip: u16, barred: bool) -> (Rect, Rect, Rect) {
    let strip_row = Rect::new(main.x, main.y, main.width, strip);
    // The bar needs a row of its own under the strip: a main area with no room for one draws neither.
    let bar = u16::from(barred && main.width > 0 && main.height > strip + 1);
    let find = Rect::new(main.x, main.y.saturating_add(strip), main.width, bar);
    let view = Rect {
        y: main.y.saturating_add(strip).saturating_add(bar),
        height: main.height.saturating_sub(strip + bar),
        ..main
    };
    (strip_row, find, view)
}

/// Hands out consecutive full-width rows of `area`.
struct Rows {
    area: Rect,
    y: u16,
}

impl Rows {
    fn next(&mut self, height: u16) -> Rect {
        let r = Rect::new(self.area.x, self.y, self.area.width, height);
        self.y += height;
        r
    }
}

/// Splits the body into the transcript and, when the side panel of `side` columns is shown, the panel beside it. A
/// takeover gives the panel the whole body and the transcript no rows, so nothing of the chat is drawn behind it.
fn split_side(body: Rect, side: Option<u16>, takeover: bool) -> (Rect, Option<Rect>) {
    match side {
        Some(_) if takeover => (Rect { height: 0, ..body }, Some(body)),
        Some(side) => {
            let transcript = Rect {
                width: body.width.saturating_sub(side),
                ..body
            };
            let runs = Rect {
                x: body.x + transcript.width,
                width: side,
                ..body
            };
            (transcript, Some(runs))
        }
        None => (body, None),
    }
}
