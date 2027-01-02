//! The pictures of the pages. A page's picture has no ink on it (that is the [`overlay`](crate::overlay)'s), so it is
//! rendered again only for another zoom, pan or width. Until the new picture is decoded the one before it stands in,
//! stretched to the new size, and it leaves the terminal after the new one is up: a page that was shown is never blank.

use std::collections::BTreeMap;
use std::sync::Arc;

use image::RgbaImage;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_tui::panel::image::{Format, ImageView, Plan};

use crate::layout::pixels;

/// The inputs of one page render. A page is drawn again only when one of them changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageKey {
    /// The file's generation: a file opened after this one has a new one.
    pub generation: u64,
    /// The page, from 0.
    pub page: usize,
    /// The zoom in percent.
    pub zoom: u16,
    /// The horizontal pan of this page, in pixels.
    pub pan: u32,
    /// The column width in cells.
    pub cols: u16,
    /// The cell in pixels.
    pub cell: (u16, u16),
}

/// A picture of a page and how it maps to the page's points.
struct Picture {
    key: PageKey,
    /// Pixels per point.
    scale: f32,
    view: ImageView,
}

/// A page's picture on the screen, and the one that takes its place when it is decoded.
#[derive(Default)]
struct Slot {
    shown: Option<Picture>,
    next: Option<Picture>,
}

/// Where a page is drawn: the cells, and the page's row in the first of them.
#[derive(Debug, Clone, Copy)]
pub struct Spot {
    /// The cells the page's shown rows take.
    pub area: Rect,
    /// The page's row in the area's first row.
    pub offset: u32,
}

/// The pictures of the pages near the viewport.
#[derive(Default)]
pub struct Pages {
    slots: BTreeMap<usize, Slot>,
    /// Escapes that take old pictures down, to write after the new ones are up.
    down: Vec<u8>,
    repaint: bool,
    /// Whether a sixel picture of the last frame is still being encoded.
    encoding: bool,
}

impl Pages {
    /// Takes the encoded picture of a page: it is shown once it is decoded.
    pub fn install(&mut self, key: PageKey, scale: f32, png: Vec<u8>, mut view: ImageView) {
        view.set_source(png, Format::Png);
        let slot = self.slots.entry(key.page).or_default();
        // A picture that was waiting to be decoded was never on the screen.
        slot.next = Some(Picture { key, scale, view });
    }

    /// Whether the page has the picture for `key`, on the screen or being decoded.
    #[must_use]
    pub fn has(&self, key: &PageKey) -> bool {
        self.slots.get(&key.page).is_some_and(|slot| {
            let newest = slot.next.as_ref().or(slot.shown.as_ref());
            newest.is_some_and(|picture| picture.key == *key)
        })
    }

    /// Whether the picture for `key` is the one on the screen.
    #[must_use]
    pub fn shows(&self, key: &PageKey) -> bool {
        let shown = self.slots.get(&key.page).and_then(|slot| slot.shown.as_ref());
        shown.is_some_and(|picture| picture.key == *key)
    }

    /// Whether a picture waits to be decoded or encoded: the screen must draw again when it is. One that does not decode
    /// is not waited for.
    #[must_use]
    pub fn waiting(&self) -> bool {
        let next = self.slots.values().filter_map(|slot| slot.next.as_ref());
        self.encoding || next.into_iter().any(|next| !next.view.failed())
    }

    /// Whether there is no picture at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Decodes the picture that waits for a page that is not on the screen, so that a scroll finds it ready. `area` is where the
    /// pages are drawn.
    pub fn decode_ahead(&mut self, page: usize, area: Rect) {
        self.promote(page, Spot { area, offset: 0 });
    }

    /// Draws the page of `key` at `spot`, not in `holes`: its picture, or the one before it stretched to its place. `overlay`
    /// is what is laid over a sixel picture. Returns `false` when there is no picture of the page yet.
    pub fn draw(&mut self, key: &PageKey, scale: f32, spot: Spot, holes: &[Rect], buf: &mut Buffer) -> bool {
        self.promote(key.page, spot);
        let Some(shown) = self.slots.get_mut(&key.page).and_then(|slot| slot.shown.as_mut()) else {
            return false;
        };
        if shown.view.plan() == Plan::Sixel {
            // Sixel cannot be stretched: the old picture stays where it is until the new one is there.
            if shown.key == *key {
                shown.view.set_top(u16::try_from(spot.offset).unwrap_or(u16::MAX));
                shown.view.render(spot.area, buf);
                self.encoding |= shown.view.pending();
            }
            return true;
        }
        if shown.view.plan() == Plan::Text {
            shown.view.render(spot.area, buf);
            return true;
        }
        if let Some((area, src)) = stand_in(key, scale, spot, shown) {
            shown.view.render_part(area, src, holes, buf);
        }
        true
    }

    /// Lays `overlay` over the sixel picture of `page` that the next draw shows.
    pub fn lay_over(&mut self, page: usize, overlay: Option<&(u64, Arc<RgbaImage>)>) {
        if let Some(slot) = self.slots.get_mut(&page) {
            for picture in slot.shown.iter_mut().chain(&mut slot.next) {
                picture.view.set_overlay(overlay.cloned());
            }
        }
    }

    /// Puts the picture that waited in the place of the one shown, once it is decoded.
    fn promote(&mut self, page: usize, spot: Spot) {
        let Some(pictures) = self.slots.get_mut(&page) else {
            return;
        };
        let ready = pictures.next.as_mut().is_some_and(|next| {
            next.view.set_top(u16::try_from(spot.offset).unwrap_or(u16::MAX));
            next.view.prepare(Rect {
                width: next.key.cols,
                ..spot.area
            })
        });
        if !ready {
            return;
        }
        let old = std::mem::replace(&mut pictures.shown, pictures.next.take());
        if let (Some(mut old), Some(new)) = (old, pictures.shown.as_mut()) {
            new.view.take_over(&mut old.view);
            self.retire(old.view);
        }
    }

    /// Takes the pages that are not in `shown` off the screen. Those `near` it keep their pictures for the scroll that
    /// brings them back; the others are freed.
    pub fn keep(&mut self, shown: &[usize], near: &[usize]) {
        self.encoding = false;
        let far: Vec<usize> = self.slots.keys().filter(|p| !near.contains(p)).copied().collect();
        for page in far {
            self.free(page);
        }
        for (_, slot) in self.slots.iter_mut().filter(|(page, _)| !shown.contains(page)) {
            if let Some(picture) = slot.shown.as_mut() {
                take_off(&mut picture.view);
            }
        }
    }

    fn free(&mut self, page: usize) {
        if let Some(slot) = self.slots.remove(&page) {
            self.retire_slot(slot);
        }
    }

    fn retire_slot(&mut self, slot: Slot) {
        for picture in [slot.shown, slot.next].into_iter().flatten() {
            self.retire(picture.view);
        }
    }

    /// Takes a picture off the terminal; the escapes wait until the new pictures are up.
    fn retire(&mut self, mut view: ImageView) {
        view.hide();
        self.repaint |= view.take_full_repaint();
        self.down.extend(view.take_pending_write().unwrap_or_default());
    }

    /// Frees every picture.
    pub fn clear(&mut self) {
        for slot in std::mem::take(&mut self.slots).into_values() {
            self.retire_slot(slot);
        }
    }

    /// Takes every picture off the terminal and keeps them, for a tab that is not shown.
    pub fn hide(&mut self) {
        for picture in self.slots.values_mut().filter_map(|slot| slot.shown.as_mut()) {
            picture.view.hide();
            self.down.extend(picture.view.take_pending_write().unwrap_or_default());
        }
    }

    /// The escapes of the last frame: those that put pictures up, and those that take old ones down.
    pub fn take_writes(&mut self) -> (Vec<u8>, Vec<u8>) {
        let up = self
            .slots
            .values_mut()
            .filter_map(|slot| slot.shown.as_mut()?.view.take_pending_write())
            .flatten()
            .collect();
        (up, std::mem::take(&mut self.down))
    }

    /// Whether the terminal has a picture of a page.
    pub fn on_terminal(&self) -> bool {
        let mut shown = self.slots.values().filter_map(|slot| slot.shown.as_ref());
        shown.any(|picture| picture.view.on_terminal())
    }

    /// Whether the screen must be cleared because a sixel picture moved.
    pub fn take_full_repaint(&mut self) -> bool {
        let mut repaint = std::mem::take(&mut self.repaint);
        for picture in self.slots.values_mut().filter_map(|slot| slot.shown.as_mut()) {
            repaint |= picture.view.take_full_repaint();
        }
        repaint
    }
}

/// Takes a page's picture off the screen and leaves it ready for when the page comes back. A sixel picture has no
/// placement to take back: it is forgotten, so that it is sent again.
fn take_off(view: &mut ImageView) {
    if view.plan() == Plan::Sixel {
        view.hide();
    } else {
        view.unplace();
    }
}

/// The cells of `spot` that `picture` can fill, and the part of it (in its pixels) that goes there: `key` and `scale` say what
/// the spot shows now, the picture was made for its own.
fn stand_in(key: &PageKey, scale: f32, spot: Spot, picture: &Picture) -> Option<(Rect, [f32; 4])> {
    let (width, height) = picture.view.natural_px()?;
    let ratio = if picture.key == *key {
        1.0
    } else {
        picture.scale / scale
    };
    let cell = [f32::from(key.cell.0), f32::from(key.cell.1)];
    // The spot's first pixel in pixels of the page at the current scale.
    let from = [pixels(key.pan), pixels(spot.offset) * cell[1]];
    let origin = [pixels(picture.key.pan), 0.0];
    let limit = [pixels(width), pixels(height)];
    let size = [spot.area.width, spot.area.height];
    let mut cells = [(0_u16, 0_u16); 2];
    let mut src = [0.0; 4];
    for axis in 0..2 {
        // A cell's edge in the picture's pixels.
        let edge = |n: u16| (from[axis] + f32::from(n) * cell[axis]) * ratio - origin[axis];
        // A cell is filled when most of it is in the picture (its last row may end inside the cell).
        let inside = |n: &u16| {
            let middle = f32::midpoint(edge(*n), edge(n + 1));
            middle >= 0.0 && middle <= limit[axis]
        };
        let first = (0..size[axis]).find(inside)?;
        let end = (first..size[axis]).rfind(inside)? + 1;
        cells[axis] = (first, end - first);
        let start = edge(first).max(0.0);
        src[axis] = start;
        src[axis + 2] = edge(end).min(limit[axis]) - start;
    }
    let [(x, w), (y, h)] = cells;
    Some((Rect::new(spot.area.x + x, spot.area.y + y, w, h), src))
}
