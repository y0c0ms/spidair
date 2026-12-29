//! The display's pixels, and which of them changed.

/// A rectangle of changed pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// The left column.
    pub x: u32,
    /// The top row.
    pub y: u32,
    /// The width in pixels.
    pub width: u32,
    /// The height in pixels.
    pub height: u32,
}

impl Span {
    /// The smallest rectangle over both.
    #[must_use]
    pub fn with(self, other: Self) -> Self {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        Self {
            x,
            y,
            width: (self.x + self.width).max(other.x + other.width) - x,
            height: (self.y + self.height).max(other.y + other.height) - y,
        }
    }
}

impl Span {
    /// The part of it on a picture of `width` by `height` pixels; `None` when there is none.
    #[must_use]
    pub fn within(self, width: u32, height: u32) -> Option<Self> {
        let part = Self {
            width: self.width.min(width.saturating_sub(self.x)),
            height: self.height.min(height.saturating_sub(self.y)),
            ..self
        };
        (part.width.min(part.height) > 0).then_some(part)
    }
}

/// A picture of the display: 4 bytes a pixel (blue, green, red, unused), rows without padding.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Frame {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl Frame {
    /// A black picture.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        let bytes = width as usize * height as usize * 4;
        Self {
            width,
            height,
            pixels: vec![0; bytes],
        }
    }

    /// The width in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// The height in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The rectangle over all of it; `None` when it has no pixels.
    #[must_use]
    pub fn whole(&self) -> Option<Span> {
        let whole = Span {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        };
        whole.within(self.width, self.height)
    }

    /// The bytes of `width` pixels of row `y` from column `x`; empty outside the picture.
    #[must_use]
    pub fn row(&self, y: u32, x: u32, width: u32) -> &[u8] {
        let end = x.saturating_add(width).min(self.width);
        let line = y as usize * self.width as usize;
        self.pixels
            .get((line + x as usize) * 4..(line + end as usize) * 4)
            .unwrap_or_default()
    }

    /// The picture at a larger size: the new columns go on with the last pixel of their row, the new rows have the colour of the
    /// bottom left corner. What a window shows until the browser has drawn its new size.
    #[must_use]
    pub fn padded(&self, width: u32, height: u32) -> Self {
        let mut out = Self::new(width.max(self.width), height.max(self.height));
        let corner = self.row(self.height.saturating_sub(1), 0, 1).to_vec();
        for y in 0..out.height {
            let row = self.row(y, 0, self.width);
            let last = row.last_chunk::<4>().map_or(corner.as_slice(), <[u8; 4]>::as_slice);
            let filled = row.iter().chain(last.iter().cycle());
            let line: Vec<u8> = filled.copied().take(out.width as usize * 4).collect();
            let span = Span {
                x: 0,
                y,
                width: out.width,
                height: 1,
            };
            out.put(span, &line);
        }
        out
    }

    /// Puts the pixels of `span` in (rows without padding); what is outside the picture is left out.
    pub fn put(&mut self, span: Span, data: &[u8]) {
        let end = span.x.saturating_add(span.width).min(self.width);
        let keep = end.saturating_sub(span.x) as usize * 4;
        for (row, line) in (span.y..self.height).zip(data.chunks_exact(span.width.max(1) as usize * 4)) {
            let at = (row as usize * self.width as usize + span.x as usize) * 4;
            if let (Some(to), Some(from)) = (self.pixels.get_mut(at..at + keep), line.get(..keep)) {
                to.copy_from_slice(from);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_that_hangs_over_the_edge_is_cut() {
        let mut frame = Frame::new(3, 2);
        let span = Span {
            x: 2,
            y: 1,
            width: 2,
            height: 2,
        };
        frame.put(span, &[1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4]);
        assert_eq!(frame.row(1, 0, 3), [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1]);
        assert_eq!(frame.row(0, 0, 3), [0; 12]);
        assert_eq!(frame.row(2, 0, 3), []);
        assert_eq!(frame.row(0, 3, 1), []);
    }

    #[test]
    fn a_larger_picture_goes_on_in_the_colours_of_its_edge() {
        let mut frame = Frame::new(2, 2);
        let whole = Span {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        };
        frame.put(whole, &[1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4]);
        let larger = frame.padded(3, 3);
        assert_eq!(larger.row(0, 0, 3), [1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2]);
        assert_eq!(larger.row(2, 0, 3), [3; 12]);
        assert_eq!(frame.padded(1, 1), frame, "never smaller");
    }

    #[test]
    fn pixels_outside_the_picture_are_left_out() {
        let mut frame = Frame::new(3, 2);
        let empty = frame.clone();
        let beside = |x, y, width| Span { x, y, width, height: 1 };
        for span in [beside(3, 0, 1), beside(9, 0, 2), beside(0, 2, 1), beside(1, 0, 0)] {
            frame.put(span, &[9; 8]);
            assert_eq!(frame, empty, "{span:?}");
        }
        assert_eq!(frame.row(0, 9, 1), []);
        assert_eq!(frame.row(9, 0, 1), []);
    }

    #[test]
    fn a_part_is_cut_to_the_picture() {
        let span = |x, y, width, height| Span { x, y, width, height };
        assert_eq!(span(1, 2, 5, 6).within(10, 10), Some(span(1, 2, 5, 6)));
        assert_eq!(span(8, 7, 5, 6).within(10, 10), Some(span(8, 7, 2, 3)));
        assert_eq!(span(10, 0, 5, 6).within(10, 10), None);
        assert_eq!(span(0, 11, 5, 6).within(10, 10), None);
        assert_eq!(span(1, 1, 0, 6).within(10, 10), None);
    }

    #[test]
    fn two_changes_become_the_rectangle_over_both() {
        let span = |x, y, width, height| Span { x, y, width, height };
        let (a, b) = (span(5, 5, 2, 2), span(1, 6, 1, 9));
        for (one, other) in [(a, b), (b, a)] {
            assert_eq!(one.with(other), span(1, 5, 6, 10));
        }
        assert_eq!(span(3, 4, 30, 40).with(span(5, 6, 2, 2)), span(3, 4, 30, 40));
    }
}
