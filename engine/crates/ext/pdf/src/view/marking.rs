//! Drawing on the pages: the pen, the shapes, the eraser, text typed on the page, and what is done with a mark that is there
//! (select, move, resize, change, delete, undo). What a drag does shows on the live sheet as it goes; the marks change once,
//! at its end, so one drag is one step of undo.

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use spidair_pdf::annot::{Annot, Grab, LINE_HEIGHT, Shape, TEXT_PAD};
use spidair_pdf::metrics;
use spidair_pdf::paint::Figure;
use spidair_pdf::wire::Request;

use super::{PdfView, Tag, cell_in};
use crate::ink::{self, Colour};
use crate::layout;
use crate::marks::new_id;
use crate::pages::Spot;
use crate::shapes::{Pick, Shapes, Tool};
use crate::toolbar::Mode;

/// The smallest and the largest font size of a new text box, in points.
const TEXT_SIZES: (f32, f32) = (8.0, 28.0);
/// How far an arrow key moves the selected mark, in points.
const NUDGE: f32 = 2.0;
/// The side of a handle on the screen, in pixels.
const HANDLE_PX: f32 = 8.0;
/// The colour of the selection's box and handles.
const HANDLE: [u8; 4] = [0x22, 0x66, 0xcc, 0xff];

/// What the drag in progress does.
#[derive(Debug, Clone)]
pub(super) enum Drag {
    /// Draws a pen stroke through these points; `straight` makes it one line from the first to the last.
    Pen {
        mark: Annot,
        points: Vec<[f32; 2]>,
        straight: bool,
    },
    /// Draws the chosen shape from `from`. `now` is `None` while the pointer has not moved.
    Shape {
        page: usize,
        from: [f32; 2],
        to: [f32; 2],
        now: Option<Annot>,
    },
    /// Moves or resizes a mark.
    Edit {
        grab: Grab,
        from: [f32; 2],
        before: Arc<Annot>,
        now: Annot,
    },
    /// Erases the marks it touches: their names.
    Erase {
        gone: Vec<String>,
        /// The highlighted lines touched, each with its page.
        lines: Vec<(usize, usize)>,
    },
}

/// Text being typed on the page.
#[derive(Debug, Clone)]
pub(super) struct Typing {
    /// The text box as it is so far.
    mark: Annot,
    /// Whether it is a mark that was there: leaving it empty deletes it.
    was_there: bool,
}

impl Typing {
    fn text_mut(&mut self) -> Option<&mut String> {
        match &mut self.mark.shape {
            Shape::Text { text, .. } => Some(text),
            _ => None,
        }
    }
}

/// The text in a text box and its place, `None` for another mark.
fn text_of(mark: &Annot) -> Option<(&str, f32, [f32; 2])> {
    match &mark.shape {
        Shape::Text { at, size, text } => Some((text, *size, *at)),
        _ => None,
    }
}

impl PdfView {
    // ---- what the sheets show ----

    /// The marks of `page` that stay as they are: not the one a drag changes, nor those the eraser has touched.
    pub(super) fn still_figures(&self, page: usize) -> Vec<Figure> {
        let hidden = self.hidden_marks();
        let still = self.marks.on_page(page).filter(|m| !hidden.contains(&m.id.as_str()));
        still.flat_map(|mark| self.figures_of(mark)).collect()
    }

    fn hidden_marks(&self) -> Vec<&str> {
        match (&self.drag, &self.typing) {
            (Some(Drag::Edit { before, .. }), _) => vec![&before.id],
            (Some(Drag::Erase { gone, .. }), _) => gone.iter().map(String::as_str).collect(),
            (_, Some(typing)) => vec![&typing.mark.id],
            _ => Vec::new(),
        }
    }

    /// Changes when [`Self::still_figures`] does.
    pub(super) fn still_rev(&self) -> u64 {
        let hidden = self
            .hidden_marks()
            .iter()
            .flat_map(|id| id.bytes())
            .fold(7, |h: u64, b| h.wrapping_mul(31).wrapping_add(u64::from(b)));
        hidden
            .wrapping_mul(31)
            .wrapping_add(self.marks.rev())
            .wrapping_mul(31)
            .wrapping_add(self.texts.rev())
    }

    /// What the drag in progress shows on `page`.
    pub(super) fn live_figures(&self, page: usize) -> Vec<Figure> {
        let live = match &self.drag {
            Some(Drag::Pen { mark, points, straight }) => Some(pen_mark(mark, points, *straight)),
            Some(Drag::Shape { now, .. }) => now.clone(),
            Some(Drag::Edit { now, .. }) => Some(now.clone()),
            _ => None,
        };
        live.filter(|mark| usize::try_from(mark.page).ok() == Some(page))
            .map(|mark| self.figures_of(&mark))
            .unwrap_or_default()
    }

    /// The box and the handles of the selected mark, when it is on `page`: eight pixels a side at any zoom.
    pub(super) fn handle_figures(&self, page: usize) -> Vec<Figure> {
        let shown = match &self.drag {
            Some(Drag::Edit { now, .. }) => Some(now),
            Some(_) => None,
            None => self.marks.selected().map(|m| &**m),
        };
        let Some(mark) = shown.filter(|m| usize::try_from(m.page).ok() == Some(page) && self.typing.is_none()) else {
            return Vec::new();
        };
        let Some(scale) = self.page_scale(page) else {
            return Vec::new();
        };
        let square = |[left, top, right, bottom]: [f32; 4], fill: Option<[u8; 4]>| Figure {
            points: vec![[left, top], [right, top], [right, bottom], [left, bottom]],
            closed: true,
            line: Some((HANDLE, 1.0 / scale)),
            fill,
            stamp: None,
        };
        let mut out = Vec::new();
        if !matches!(mark.shape, Shape::Line { .. }) {
            out.push(square(mark.bounds(), None));
        }
        let half = HANDLE_PX / 2.0 / scale;
        for [x, y] in mark.handles() {
            out.push(square([x - half, y - half, x + half, y + half], Some([255; 4])));
        }
        out
    }

    /// What is painted for a mark: a text box is the helper's picture of it (see [`crate::texts`]).
    fn figures_of(&self, mark: &Annot) -> Vec<Figure> {
        match self.texts.stamp(mark) {
            Some(stamp) => {
                let [left, top, right, bottom] = mark.bounds();
                vec![Figure {
                    points: vec![[left, top], [right, top], [right, bottom], [left, bottom]],
                    closed: true,
                    line: None,
                    fill: None,
                    stamp: Some(stamp),
                }]
            }
            None => mark.figures(),
        }
    }

    /// Asks the helper for the pictures of the text boxes on `page` that have none for this scale. Not while one is dragged:
    /// its picture is stretched until the drag ends.
    pub(super) fn request_texts(&mut self, page: usize) {
        if self.drag.is_some() || self.worker.is_none() {
            return;
        }
        let Some(scale) = self.page_scale(page) else {
            return;
        };
        let wanted: Vec<Arc<Annot>> = self
            .marks
            .on_page(page)
            .filter(|m| text_of(m).is_some())
            .cloned()
            .collect();
        for mark in wanted {
            if let Some(look) = self.texts.wants(&mark, scale) {
                let annot = Annot::clone(&mark);
                self.ask(Tag::TextBox(self.generation, look), Request::TextBox { annot, scale });
            }
        }
    }

    // ---- text on the page as cells ----

    /// The texts of `page` that are drawn as cells: the one being typed, and one whose picture is not there yet. Each with the
    /// cells it takes, which the page's picture leaves out.
    pub(super) fn cell_texts(&self, page: usize, spot: Spot) -> Vec<(Rect, Annot)> {
        let typed = self.typing.iter().map(|t| &t.mark);
        let bare = self.marks.on_page(page).map(|m| &**m).filter(|mark| {
            let typed_over = self.typing.as_ref().is_some_and(|t| t.mark.id == mark.id);
            text_of(mark).is_some() && self.texts.stamp(mark).is_none() && !typed_over
        });
        typed
            .filter(|m| usize::try_from(m.page).ok() == Some(page))
            .chain(bare)
            .filter_map(|mark| Some((self.text_cells(mark, spot)?, mark.clone())))
            .collect()
    }

    fn text_cells(&self, mark: &Annot, spot: Spot) -> Option<Rect> {
        let (text, _, at) = text_of(mark)?;
        let page = usize::try_from(mark.page).ok()?;
        let layout = self.layout.as_ref()?;
        let scale = self.page_scale(page)?;
        let pan = self.key_for(page, layout.cols, layout.cell).pan;
        let col = ((at[0] + TEXT_PAD) * scale - layout::pixels(pan)) / f32::from(layout.cell.0);
        let row = (at[1] + TEXT_PAD) * scale / f32::from(layout.cell.1) - layout::pixels(spot.offset);
        let (col, row) = (layout::whole_cell(col)?, layout::whole_cell(row)?);
        let longest = text.split('\n').map(|line| line.chars().count()).max().unwrap_or(0);
        // One cell for the cursor.
        let width = u16::try_from(longest + 1).unwrap_or(u16::MAX);
        let height = u16::try_from(text.split('\n').count()).unwrap_or(u16::MAX);
        let area = Rect::new(
            spot.area.x.checked_add(col)?,
            spot.area.y.checked_add(row)?,
            width,
            height,
        );
        let area = area.intersection(spot.area);
        (!area.is_empty()).then_some(area)
    }

    pub(super) fn draw_cell_text(&self, area: Rect, mark: &Annot, buf: &mut Buffer) {
        let Some((text, ..)) = text_of(mark) else {
            return;
        };
        let [r, g, b] = mark.color;
        // White paper, or a dark one under a pale text.
        let pale = u16::from(r) + u16::from(g) + u16::from(b) > 600;
        let paper = if pale {
            Color::Rgb(40, 40, 40)
        } else {
            Color::Rgb(255, 255, 255)
        };
        let style = Style::default().fg(Color::Rgb(r, g, b)).bg(paper);
        let typed = self.typing.as_ref().is_some_and(|t| t.mark.id == mark.id);
        let last = text.split('\n').count().saturating_sub(1);
        for (i, (line, y)) in text.split('\n').zip(area.y..area.bottom()).enumerate() {
            let width = usize::from(area.width);
            let blank = " ".repeat(width);
            buf.set_stringn(area.x, y, &blank, width, style);
            // The end of a long line is where the cursor is, so that is the part that shows.
            let hidden = (line.chars().count() + 1).saturating_sub(width);
            let shown: String = line.chars().skip(hidden).collect();
            let (x, _) = buf.set_stringn(area.x, y, &shown, width, style);
            if typed && i == last && x < area.right() {
                buf.set_string(x, y, " ", style.add_modifier(Modifier::REVERSED));
            }
        }
    }

    // ---- the mouse ----

    /// How near the pointer must be to a mark to be on it, in points of `page`: a little over half a cell.
    fn reach(&self, page: usize) -> f32 {
        let cell_w = self.layout.as_ref().map_or(10, |l| l.cell.0);
        self.page_scale(page)
            .map_or(4.0, |scale| 0.7 * f32::from(cell_w) / scale)
    }

    /// What of the selected mark is at `at` on `page`: a handle, or its body.
    fn grab_at(&self, page: usize, at: [f32; 2]) -> Option<(Arc<Annot>, Grab)> {
        let mark = self
            .marks
            .selected()
            .filter(|m| usize::try_from(m.page).ok() == Some(page))?;
        let reach = self.reach(page);
        let near = |h: &[f32; 2]| (h[0] - at[0]).hypot(h[1] - at[1]);
        let handles = mark.handles();
        let nearest = (0..handles.len()).min_by(|a, b| near(&handles[*a]).total_cmp(&near(&handles[*b])));
        let grab = match nearest.filter(|i| near(&handles[*i]) <= reach * 1.3) {
            Some(handle) => Grab::Handle(handle),
            None if mark.hit(at, reach) => Grab::Body,
            None => return None,
        };
        Some((Arc::clone(mark), grab))
    }

    /// Whether a press here is for a mark: on one, or anywhere while one is selected (the press lets go of it).
    pub(super) fn press_is_for_a_mark(&self, column: u16, row: u16) -> bool {
        self.marks.selected().is_some()
            || self
                .peek_point(column, row)
                .is_some_and(|(page, at)| self.marks.hit(page, at, self.reach(page)).is_some())
    }

    /// A press in the page area. `true` when it does something.
    pub(super) fn press(&mut self, ev: MouseEvent) -> bool {
        if self.typing.is_some() {
            // A press beside the text keeps it, and does nothing else: the next one draws.
            self.keep_typed();
            return true;
        }
        let Some((page, at)) = self.doc_point(ev.column, ev.row) else {
            return false;
        };
        let shift = ev.modifiers.contains(KeyModifiers::SHIFT);
        let number = u32::try_from(page).unwrap_or(0);
        let on_selected = (self.mode != Mode::Pen && self.mode != Mode::Erase)
            .then(|| self.grab_at(page, at))
            .flatten();
        self.live_rev += 1;
        if let Some((before, grab)) = on_selected {
            let now = Annot::clone(&before);
            self.drag = Some(Drag::Edit {
                grab,
                from: at,
                before,
                now,
            });
            return true;
        }
        match self.mode {
            Mode::Pen => {
                self.marks.select(None);
                let mark = Annot {
                    id: new_id(),
                    page: number,
                    color: self.pen.rgb(),
                    width: self.pen_width_pt(page),
                    filled: false,
                    shape: Shape::Ink { strokes: Vec::new() },
                };
                self.drag = Some(Drag::Pen {
                    mark,
                    points: vec![at],
                    // The menu's switch is for shapes: only Shift straightens the pen.
                    straight: shift,
                });
            }
            Mode::Shapes => {
                self.marks.select(None);
                self.drag = Some(Drag::Shape {
                    page,
                    from: at,
                    to: at,
                    now: None,
                });
            }
            Mode::Erase => {
                self.marks.select(None);
                self.drag = Some(Drag::Erase {
                    gone: Vec::new(),
                    lines: Vec::new(),
                });
                self.erase_at(page, at);
            }
            Mode::Scroll => return self.press_on_mark(page, at),
            Mode::Highlight => return false,
        }
        true
    }

    /// A press in scroll mode: takes the mark under it, to move it at once, or lets go of the selected one.
    fn press_on_mark(&mut self, page: usize, at: [f32; 2]) -> bool {
        let had = self.marks.selected().is_some();
        let hit = self.marks.hit(page, at, self.reach(page)).cloned();
        self.marks.select(hit.as_ref().map(|m| m.id.clone()));
        let Some(before) = hit else {
            return had;
        };
        let now = Annot::clone(&before);
        self.drag = Some(Drag::Edit {
            grab: Grab::Body,
            from: at,
            before,
            now,
        });
        true
    }

    /// The pointer moved with the button down. `true` when a drag is on.
    pub(super) fn drag_to(&mut self, ev: MouseEvent) -> bool {
        if self.drag.is_none() {
            return false;
        }
        let Some((page, at)) = self.doc_point(ev.column, ev.row) else {
            return true;
        };
        let held = ev.modifiers.contains(KeyModifiers::SHIFT);
        let shift = held || self.shapes.regular;
        let look = (self.shapes.tool, self.pen.rgb(), self.shapes.filled);
        let width = self.pen_width_pt(page);
        match self.drag.as_mut() {
            Some(Drag::Pen { mark, points, straight }) if on(mark, page) => {
                *straight = held;
                points.push(at);
            }
            Some(Drag::Shape {
                page: started,
                from,
                to,
                now,
            }) if *started == page => {
                *to = at;
                let (tool, color, filled) = look;
                let id = now.as_ref().map_or_else(new_id, |mark| mark.id.clone());
                *now = tool.shape(*from, at, shift).map(|shape| Annot {
                    id,
                    page: u32::try_from(page).unwrap_or(0),
                    color,
                    width,
                    filled: filled && matches!(shape, Shape::Rect { .. } | Shape::Ellipse { .. }),
                    shape,
                });
            }
            Some(Drag::Edit {
                grab,
                from,
                before,
                now,
            }) if on(before, page) => {
                *now = match *grab {
                    Grab::Body => before.moved([at[0] - from[0], at[1] - from[1]]),
                    Grab::Handle(handle) => before.resized(handle, at, shift),
                };
            }
            Some(Drag::Erase { .. }) => self.erase_at(page, at),
            _ => {}
        }
        self.live_rev += 1;
        true
    }

    /// The button is released: what the drag made is kept. `true` when a drag was on.
    pub(super) fn release(&mut self) -> bool {
        let Some(drag) = self.drag.take() else {
            return false;
        };
        self.live_rev += 1;
        match drag {
            Drag::Pen { mark, points, straight } => self.marks.add(pen_mark(&mark, &points, straight)),
            Drag::Shape { page, from, to, now } => return self.place_shape(page, (from, to), now),
            Drag::Edit { now, .. } => self.marks.replace(now),
            Drag::Erase { gone, lines } => {
                self.marks.delete(&gone);
                self.save_notes();
                self.remove_highlights(|h| {
                    lines
                        .iter()
                        .any(|&(page, line)| h.page == page && h.lines.contains(&line))
                });
                return true;
            }
        }
        self.save_notes();
        true
    }

    /// The end of a drag with a shape: it is kept and selected, so it can be adjusted. A click places a tick or a cross, starts
    /// a text, and with another shape takes the mark under it.
    fn place_shape(&mut self, page: usize, (from, to): ([f32; 2], [f32; 2]), now: Option<Annot>) -> bool {
        if self.shapes.tool == Tool::Text {
            let size = self.text_size(page);
            let mark = Annot {
                id: new_id(),
                page: u32::try_from(page).unwrap_or(0),
                color: self.pen.rgb(),
                width: 0.0,
                filled: false,
                shape: Shape::Text {
                    // The pointer is in the middle of the first line.
                    at: [from[0], from[1] - size * LINE_HEIGHT / 2.0],
                    size,
                    text: String::new(),
                },
            };
            self.typing = Some(Typing { mark, was_there: false });
            return true;
        }
        // A shape of a click has no sides to make even.
        let clicked = self.shapes.tool.shape(from, to, false).map(|shape| Annot {
            id: new_id(),
            page: u32::try_from(page).unwrap_or(0),
            color: self.pen.rgb(),
            width: self.pen_width_pt(page),
            filled: false,
            shape,
        });
        if let Some(mark) = now.or(clicked) {
            let id = mark.id.clone();
            self.marks.add(mark);
            self.marks.select(Some(id));
            self.save_notes();
        } else {
            let hit = self.marks.hit(page, from, self.reach(page)).map(|m| m.id.clone());
            self.marks.select(hit);
        }
        true
    }

    /// The font size of a text typed on `page`: about as large as it is on the screen while it is typed, in whole points.
    fn text_size(&self, page: usize) -> f32 {
        let cell_h = self.layout.as_ref().map_or(20, |l| l.cell.1);
        let on_screen = self
            .page_scale(page)
            .map_or(12.0, |scale| 0.75 * f32::from(cell_h) / scale);
        on_screen.round().clamp(TEXT_SIZES.0, TEXT_SIZES.1)
    }

    /// The eraser is at `at`: the marks it touches go when the button is released.
    fn erase_at(&mut self, page: usize, at: [f32; 2]) {
        let reach = 1.5 * self.reach(page);
        if let Some(Drag::Erase { gone, lines }) = self.drag.as_mut() {
            let touched = self.marks.on_page(page).filter(|m| m.hit(at, reach));
            let new: Vec<String> = touched.map(|m| m.id.clone()).filter(|id| !gone.contains(id)).collect();
            // A mark lies over the text: the highlight under it stays.
            if new.is_empty() {
                let [x, y] = at;
                let inside = |b: &[f32; 4]| (b[0]..=b[2]).contains(&x) && (b[1]..=b[3]).contains(&y);
                let boxes = self.boxes.get(&page).into_iter().flatten().enumerate();
                lines.extend(boxes.filter(|(_, b)| inside(b)).map(|(line, _)| (page, line)));
            }
            gone.extend(new);
        }
    }

    /// The pen's width on `page` in page points: its pixels at the fitted width.
    pub(super) fn pen_width_pt(&self, page: usize) -> f32 {
        let Some(layout) = self.layout.as_ref() else {
            return f32::from(self.pen.width_px);
        };
        let fit = f32::from(layout.cols) * f32::from(layout.cell.0);
        // The page of a drag may be gone: the file was read again with fewer.
        let page_w = self.pages.get(page).map_or(612.0, |p| p.w);
        ink::width_points(self.pen.width_px, page_w, fit)
    }

    /// The pixels the line of `mark` has at the fitted width, and the width of one of them in page points.
    fn line_pixels(&self, mark: &Annot) -> (f32, f32) {
        let fit = self
            .layout
            .as_ref()
            .map_or(0.0, |l| f32::from(l.cols) * f32::from(l.cell.0));
        let page = usize::try_from(mark.page).unwrap_or(0);
        let page_w = self.pages.get(page).map_or(612.0, |p| p.w);
        let pixel = ink::width_points(1, page_w, fit);
        ((mark.width / pixel).round(), pixel)
    }

    // ---- the menu ----

    /// Opens the shapes menu, or closes it. Opening it chooses the mode, so that the shape used last can be drawn at once.
    pub(super) fn toggle_shapes(&mut self) {
        let was_open = self.shapes.is_open();
        self.set_mode(Mode::Shapes);
        if !was_open {
            self.shapes.toggle();
        }
    }

    /// The cells of the open menu.
    pub(super) fn menu_area(&self, page_area: Rect) -> Option<Rect> {
        let button = self.hits.iter().find(|h| h.mode == Mode::Shapes)?.area;
        self.shapes.menu_area(button, page_area)
    }

    /// A press while the menu is open: a pick, or one beside it, which closes it.
    pub(super) fn press_with_menu(&mut self, column: u16, row: u16) {
        match self.shapes.pick_at(column, row) {
            Some(pick) => self.pick(pick),
            None => self.shapes.close(),
        }
    }

    fn pick(&mut self, pick: Pick) {
        match pick {
            Pick::Tool(tool) => {
                self.shapes.tool = tool;
                self.shapes.close();
            }
            Pick::Colour(index) => self.pen.colour = Colour::Default(index),
            Pick::Width(by) => self.pen.change_width(by),
            Pick::Fill => self.shapes.filled = !self.shapes.filled,
            Pick::Regular => self.shapes.regular = !self.shapes.regular,
            Pick::Nothing => {}
        }
    }

    /// A key while the menu is open: it has them all.
    pub(super) fn menu_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.shapes.close(),
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => self.shapes.step(true),
            KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => self.shapes.step(false),
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(tool) = self.shapes.at_cursor() {
                    self.pick(Pick::Tool(tool));
                }
            }
            KeyCode::Char(c) => {
                if let Some(pick) = Shapes::pick_key(c) {
                    self.pick(pick);
                }
            }
            _ => {}
        }
    }

    // ---- keys on a mark ----

    /// The keys of the selected mark. `Some` when it takes the key.
    pub(super) fn selected_key(&mut self, key: KeyEvent) -> Option<bool> {
        let mark = Arc::clone(self.marks.selected()?);
        let by = match key.code {
            KeyCode::Left => Some([-NUDGE, 0.0]),
            KeyCode::Right => Some([NUDGE, 0.0]),
            KeyCode::Up => Some([0.0, -NUDGE]),
            KeyCode::Down => Some([0.0, NUDGE]),
            _ => None,
        };
        if let Some(by) = by {
            self.change_mark(nudged(&mark, by, key.modifiers.contains(KeyModifiers::SHIFT)));
            return Some(true);
        }
        match key.code {
            KeyCode::Esc => {
                self.marks.select(None);
                self.live_rev += 1;
            }
            KeyCode::Delete | KeyCode::Backspace | KeyCode::Char('d') => {
                self.marks.delete(std::slice::from_ref(&mark.id));
                self.marks.select(None);
                self.live_rev += 1;
                self.save_notes();
            }
            KeyCode::Enter if text_of(&mark).is_some() => {
                self.typing = Some(Typing {
                    mark: Annot::clone(&mark),
                    was_there: true,
                });
                self.live_rev += 1;
            }
            KeyCode::Char(c @ '1'..='8') => {
                self.pick(Shapes::pick_key(c)?);
                self.change_mark(Annot {
                    color: self.pen.rgb(),
                    ..Annot::clone(&mark)
                });
            }
            KeyCode::Char('+' | '=') => self.widen(&mark, 1),
            KeyCode::Char('-') => self.widen(&mark, -1),
            KeyCode::Char('f') if matches!(mark.shape, Shape::Rect { .. } | Shape::Ellipse { .. }) => {
                self.shapes.filled = !mark.filled;
                self.change_mark(Annot {
                    filled: !mark.filled,
                    ..Annot::clone(&mark)
                });
            }
            _ => return None,
        }
        Some(true)
    }

    /// The mark's line wider or thinner by a pixel, or a text box's letters larger or smaller by a point.
    fn widen(&mut self, mark: &Annot, by: i8) {
        let changed = if let Some((text, size, at)) = text_of(mark) {
            let size = (size + f32::from(by)).clamp(4.0, 200.0);
            let text = text.to_owned();
            Annot {
                shape: Shape::Text { at, size, text },
                ..mark.clone()
            }
        } else {
            // The mark's own width, not the pen's. A line wider than the pen goes is not cut down by `+`.
            let (was, pixel) = self.line_pixels(mark);
            let px = (was + f32::from(by)).clamp(was.min(1.0), was.max(f32::from(ink::WIDTH_MAX)));
            // The pen takes it, as it takes a mark's colour, so the next shape matches.
            self.pen.width_px = ink::nearest_width(px);
            Annot {
                width: px * pixel,
                ..mark.clone()
            }
        };
        self.change_mark(changed);
    }

    fn change_mark(&mut self, mark: Annot) {
        self.marks.replace(mark);
        self.live_rev += 1;
        self.save_notes();
    }

    /// Tab: the next mark on the pages shown is selected.
    pub(super) fn select_next(&mut self, forward: bool) -> bool {
        let pages: Vec<usize> = self.shown_pages.clone();
        let found = self.marks.select_next(&pages, forward).is_some();
        self.live_rev += u64::from(found);
        found
    }

    /// `u` and `U`: takes the last change back, or makes it again.
    pub(super) fn undo(&mut self, back: bool) {
        if back && !self.erased.is_empty() {
            let back_again = std::mem::take(&mut self.erased);
            self.highlights.extend(back_again);
            self.live_rev += 1;
            self.save_notes();
            return;
        }
        let done = if back { self.marks.undo() } else { self.marks.redo() };
        if !done {
            self.notice = Some(if back { "nothing to undo" } else { "nothing to redo" }.into());
            return;
        }
        self.live_rev += 1;
        self.save_notes();
    }

    // ---- typing ----

    /// A key while text is typed on the page: it has them all.
    pub(super) fn typing_key(&mut self, key: KeyEvent) {
        let new_line = key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Esc => {
                self.typing = None;
                self.live_rev += 1;
            }
            KeyCode::Enter if !new_line => self.keep_typed(),
            KeyCode::Enter => self.type_text("\n"),
            KeyCode::Backspace => {
                if let Some(text) = self.typing.as_mut().and_then(Typing::text_mut) {
                    text.pop();
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                let mut utf8 = [0_u8; 4];
                self.type_text(c.encode_utf8(&mut utf8));
            }
            _ => {}
        }
    }

    /// Adds typed or pasted text.
    pub(super) fn type_text(&mut self, typed: &str) {
        let typed = typed.replace("\r\n", "\n").replace(['\r', '\t'], " ");
        if let Some(text) = self.typing.as_mut().and_then(Typing::text_mut) {
            text.extend(typed.chars().filter(|c| *c == '\n' || !c.is_control()));
        }
    }

    /// The typed text becomes a mark, its lines cut at the page's edge. An empty one is dropped, or deletes the box it was in.
    pub(super) fn keep_typed(&mut self) {
        let Some(Typing { mut mark, was_there }) = self.typing.take() else {
            return;
        };
        self.live_rev += 1;
        let page_w = usize::try_from(mark.page)
            .ok()
            .and_then(|p| self.pages.get(p))
            .map_or(612.0, |p| p.w);
        let id = mark.id.clone();
        let Shape::Text { at, size, text } = &mut mark.shape else {
            return;
        };
        *text = wrapped(text.trim_end(), *size, page_w - at[0] - 2.0 * TEXT_PAD);
        let missing = metrics::missing(text);
        match (text.is_empty(), was_there) {
            (true, false) => return,
            (true, true) => self.marks.delete(&[id]),
            (false, true) => self.marks.replace(mark),
            (false, false) => {
                self.marks.add(mark);
                self.marks.select(Some(id));
            }
        }
        if !missing.is_empty() {
            self.notice = Some(format!("the PDF font has no {missing}: other readers show ? there"));
        }
        self.save_notes();
    }

    /// Whether `Esc` has something here to close first.
    pub(super) fn esc_closes(&self) -> bool {
        self.typing.is_some()
            || self.clickable.page_entry.is_some()
            || self.shapes.is_open()
            || self.picker_open
            || self.confirm_signed.is_some()
            || self.marks.selected().is_some()
            || self.text_selection.is_some()
    }

    /// The key line while a mark, the menu or a text has the keys.
    pub(super) fn marking_hint(&self) -> Option<String> {
        if self.typing.is_some() {
            return Some("type the text · enter keeps it · alt+enter new line · esc drops it".into());
        }
        if self.shapes.is_open() {
            return Some("↑↓ and enter, or a shape's key · esc closes".into());
        }
        let mark = self.marks.selected()?;
        let own = match &mark.shape {
            Shape::Text { .. } => "enter edit text · +/- size",
            Shape::Rect { .. } | Shape::Ellipse { .. } => "f fill · +/- width",
            _ => "+/- width",
        };
        Some(format!(
            "drag to move, handles to resize · d delete · 1-8 colour · {own} · u undo · esc done"
        ))
    }

    /// The key line of the shapes mode with nothing selected.
    pub(super) fn shapes_hint(&self) -> String {
        let tool = self.shapes.tool;
        let how = match tool {
            Tool::Text => "click where the text goes",
            Tool::Tick | Tool::Cross => "click or drag to place it",
            Tool::Rectangle => "drag to draw · shift square",
            Tool::Ellipse => "drag to draw · shift circle",
            Tool::Line | Tool::Arrow => "drag to draw · shift straight",
        };
        format!("{}: {how} · a menu · u undo · w save in PDF", tool.name())
    }

    /// Whether the cell is on the page area and the press there is for drawing or for a mark.
    pub(super) fn marking_grabs(&self, ev: MouseEvent, page_area: Rect) -> bool {
        if self.shapes.is_open() || self.typing.is_some() {
            return true;
        }
        cell_in(page_area, ev.column, ev.row)
            && match self.mode {
                Mode::Pen | Mode::Shapes | Mode::Erase => true,
                Mode::Scroll => self.press_is_for_a_mark(ev.column, ev.row),
                Mode::Highlight => false,
            }
    }
}

fn on(mark: &Annot, page: usize) -> bool {
    usize::try_from(mark.page).ok() == Some(page)
}

/// The mark moved by `by`, or with `resize` its last corner (the end of a line).
fn nudged(mark: &Annot, by: [f32; 2], resize: bool) -> Annot {
    if !resize {
        return mark.moved(by);
    }
    let last = if matches!(mark.shape, Shape::Line { .. }) { 1 } else { 2 };
    let [x, y] = mark.handles()[last];
    mark.resized(last, [x + by[0], y + by[1]], false)
}

/// The mark of a pen stroke through `points`: smooth, or one straight line.
fn pen_mark(mark: &Annot, points: &[[f32; 2]], straight: bool) -> Annot {
    let stroke = match points {
        [first, .., last] if straight => vec![*first, spidair_pdf::annot::snapped(*first, *last)],
        _ => ink::smooth(points),
    };
    Annot {
        shape: Shape::Ink { strokes: vec![stroke] },
        ..mark.clone()
    }
}

/// `text` with its lines broken between words so that none is wider than `width` points. A word that is wider stays whole.
pub(super) fn wrapped(text: &str, size: f32, width: f32) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in text.split('\n') {
        // `None` before the first word: a space at the start of the line is an empty word, and it stays.
        let mut current: Option<String> = None;
        for word in line.split(' ') {
            let longer = current
                .as_ref()
                .map_or_else(|| word.to_owned(), |c| format!("{c} {word}"));
            let has_words = current.as_ref().is_some_and(|c| !c.trim().is_empty());
            if has_words && metrics::line_width(&longer, size) > width {
                out.extend(current.replace(word.to_owned()));
            } else {
                current = Some(longer);
            }
        }
        out.extend(current);
    }
    out.join("\n")
}
