//! The text lines of a page with their boxes, read from the glyphs the page draws (hayro). A line is a run of glyphs on one
//! baseline with no wide gap in it; a page with a column gutter reads down its left column, then its right, and a line
//! that crosses the gutter (a heading) is read where it lies. The boxes are in page points from the top-left corner, as
//! the pen's ink is.

use hayro::hayro_interpret::font::GlyphRun;
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, InterpreterCache, InterpreterSettings, SoftMask,
    interpret_page, util::TransformExt,
};
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::{BezPath, Point, Rect};

use crate::wire::TextLine;

/// The narrowest empty strip of the page that is a column gutter, in points.
const GUTTER: f32 = 12.0;
/// A gap between two glyphs wider than this many ems ends a segment (a gutter, or the gap between two columns of text).
const SEGMENT_GAP_EMS: f32 = 1.0;
/// A gap wider than this many ems is a word space, so a space goes between the glyphs.
const WORD_GAP_EMS: f32 = 0.2;

/// The text lines of page `index` (from 0), in reading order.
pub fn page_lines(pdf: &Pdf, index: u32) -> Result<Vec<TextLine>, String> {
    let pages = pdf.pages();
    let page = pages
        .get(index as usize)
        .ok_or_else(|| format!("no page {} in a PDF of {} pages", index + 1, pages.len()))?;
    let (width, height) = page.render_dimensions();
    let cache = InterpreterCache::new();
    let mut context = Context::new(
        page.initial_transform(true).to_kurbo(),
        Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
        &cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut device = Glyphs::default();
    interpret_page(page, &mut context, &mut device);
    Ok(reading_order(device.glyphs))
}

/// A device coordinate in points. Page coordinates are far below the 2^24 an f32 holds exactly.
#[expect(
    clippy::cast_possible_truncation,
    reason = "page coordinates in points are far below the range where an f32 loses its precision"
)]
fn pt(v: f64) -> f32 {
    v as f32
}

/// The text of a glyph's Unicode mapping.
fn bf_text(bf: BfString) -> String {
    match bf {
        BfString::Char(c) => c.to_string(),
        BfString::String(s) => s,
    }
}

/// One glyph on the page: its text, its horizontal extent, its baseline and its em size, in page points.
#[derive(Debug, Clone, PartialEq)]
struct Glyph {
    text: String,
    x0: f32,
    x1: f32,
    baseline: f32,
    size: f32,
}

/// Collects the glyphs a page draws. Filled text and invisible text (an OCR layer) are text; the stroke of a run that is
/// also filled is the same glyphs again, so it is skipped.
#[derive(Default)]
struct Glyphs {
    glyphs: Vec<Glyph>,
}

impl<'a> Device<'a> for Glyphs {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}

    fn push_clip_path(&mut self, _: &ClipPath) {}

    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode, _: bool, _: bool) {}

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        if matches!(mode, DrawMode::Stroke(_)) {
            return;
        }
        let placed: Vec<(Point, f32, String)> = run
            .glyphs()
            .iter()
            .map(|glyph| {
                let m = props.transform * glyph.transform();
                let origin = m * Point::ZERO;
                let em = (m * Point::new(0.0, 1000.0) - origin).hypot();
                let text = glyph.as_unicode().map(bf_text).unwrap_or_default();
                (origin, pt(em), text)
            })
            .collect();
        for (i, (origin, em, text)) in placed.iter().enumerate() {
            // The glyph runs to the next glyph of the run on its baseline; the last one takes half an em.
            let next = placed.get(i + 1).map(|(p, _, _)| *p);
            let run_on = next.is_some_and(|p| (p.y - origin.y).abs() <= f64::from(0.5 * em) && p.x > origin.x);
            let x1 = match next {
                Some(p) if run_on => pt(p.x),
                _ => pt(origin.x) + 0.5 * em,
            };
            self.glyphs.push(Glyph {
                text: text.clone(),
                x0: pt(origin.x),
                x1,
                baseline: pt(origin.y),
                size: *em,
            });
        }
    }

    fn draw_image(&mut self, _: hayro::hayro_interpret::Image<'a, '_>, _: hayro::hayro_interpret::ImageDrawProps<'a>) {}

    fn pop_clip(&mut self) {}

    fn pop_transparency_group(&mut self) {}
}

/// A run of glyphs on one baseline with no wide gap in it: the unit a line is made of.
#[derive(Debug, Clone, PartialEq)]
struct Segment {
    text: String,
    bbox: [f32; 4],
}

/// The lines of the glyphs, in reading order: rows, then the segments of each row, then the columns.
fn reading_order(mut glyphs: Vec<Glyph>) -> Vec<TextLine> {
    glyphs.sort_by(|a, b| a.baseline.total_cmp(&b.baseline).then(a.x0.total_cmp(&b.x0)));
    let mut segments = Vec::new();
    let mut row: Vec<Glyph> = Vec::new();
    for glyph in glyphs {
        let joins = row
            .first()
            .is_some_and(|first| (glyph.baseline - first.baseline).abs() <= 0.5 * first.size);
        if !joins && !row.is_empty() {
            segments.extend(row_segments(std::mem::take(&mut row)));
        }
        row.push(glyph);
    }
    segments.extend(row_segments(row));
    segments.retain(|s| !s.text.is_empty());
    columns(segments)
}

/// The segments of one row (glyphs on one baseline, sorted by x): a segment ends at a gap wider than the segment gap.
fn row_segments(mut row: Vec<Glyph>) -> Vec<Segment> {
    row.sort_by(|a, b| a.x0.total_cmp(&b.x0));
    let mut out: Vec<Segment> = Vec::new();
    let mut current: Vec<&Glyph> = Vec::new();
    for glyph in &row {
        if let Some(prev) = current.last()
            && glyph.x0 - prev.x1 > SEGMENT_GAP_EMS * glyph.size.max(prev.size)
        {
            out.push(segment_of(&current));
            current.clear();
        }
        current.push(glyph);
    }
    if !current.is_empty() {
        out.push(segment_of(&current));
    }
    out
}

/// A segment's text (its glyphs, a space where the gap is a word space, whitespace collapsed) and its box.
fn segment_of(glyphs: &[&Glyph]) -> Segment {
    let mut text = String::new();
    let mut prev: Option<&Glyph> = None;
    for glyph in glyphs {
        if let Some(p) = prev
            && glyph.x0 - p.x1 > WORD_GAP_EMS * glyph.size.max(p.size)
            && !text.ends_with(' ')
        {
            text.push(' ');
        }
        text.push_str(&glyph.text);
        prev = Some(glyph);
    }
    let x0 = glyphs.iter().map(|g| g.x0).fold(f32::INFINITY, f32::min);
    let x1 = glyphs.iter().map(|g| g.x1).fold(f32::NEG_INFINITY, f32::max);
    let top = glyphs
        .iter()
        .map(|g| g.baseline - 0.8 * g.size)
        .fold(f32::INFINITY, f32::min);
    let bottom = glyphs
        .iter()
        .map(|g| g.baseline + 0.2 * g.size)
        .fold(f32::NEG_INFINITY, f32::max);
    Segment {
        text: text.split_whitespace().collect::<Vec<_>>().join(" "),
        bbox: [x0, top, x1, bottom],
    }
}

/// Orders the segments: top to bottom, with a page that has a column gutter read down each column before the next. A
/// segment that crosses the gutter (a heading) ends the columns above it.
fn columns(mut segments: Vec<Segment>) -> Vec<TextLine> {
    segments.sort_by(|a, b| a.bbox[1].total_cmp(&b.bbox[1]));
    let Some((gutter_start, gutter_end)) = find_gutter(&segments) else {
        return segments.into_iter().map(to_line).collect();
    };
    let mut out = Vec::new();
    let (mut left, mut right): (Vec<Segment>, Vec<Segment>) = (Vec::new(), Vec::new());
    for s in segments {
        if s.bbox[2] <= gutter_start {
            left.push(s);
        } else if s.bbox[0] >= gutter_end {
            right.push(s);
        } else {
            out.extend(left.drain(..).map(to_line));
            out.extend(right.drain(..).map(to_line));
            out.push(to_line(s));
        }
    }
    out.extend(left.into_iter().map(to_line));
    out.extend(right.into_iter().map(to_line));
    out
}

/// The gutter between two columns, as `(start, end)` in points: the widest empty strip of at least [`GUTTER`] nearest the
/// middle of the text, with text on both sides. Segments wider than 60% of the text's width are headings and do not count.
fn find_gutter(segments: &[Segment]) -> Option<(f32, f32)> {
    let lo = segments.iter().map(|s| s.bbox[0]).fold(f32::INFINITY, f32::min);
    let hi = segments.iter().map(|s| s.bbox[2]).fold(f32::NEG_INFINITY, f32::max);
    let span = hi - lo;
    let mut spans: Vec<(f32, f32)> = segments
        .iter()
        .filter(|s| s.bbox[2] - s.bbox[0] <= 0.6 * span)
        .map(|s| (s.bbox[0], s.bbox[2]))
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut union: Vec<(f32, f32)> = Vec::new();
    for (a, b) in spans {
        match union.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => union.push((a, b)),
        }
    }
    let centre = f32::midpoint(lo, hi);
    union
        .windows(2)
        .map(|pair| (pair[0].1, pair[1].0))
        .filter(|(start, end)| end - start >= GUTTER)
        .filter(|(start, end)| {
            segments.iter().any(|s| s.bbox[2] <= *start) && segments.iter().any(|s| s.bbox[0] >= *end)
        })
        .min_by(|a, b| {
            (f32::midpoint(a.0, a.1) - centre)
                .abs()
                .total_cmp(&(f32::midpoint(b.0, b.1) - centre).abs())
        })
}

fn to_line(s: Segment) -> TextLine {
    TextLine {
        text: s.text,
        bbox: s.bbox,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::write_pdf;

    /// Opens the PDF `content` (a page's content stream) written to a temp file.
    fn open(content: &str, dir: &tempfile::TempDir) -> Pdf {
        let path = dir.path().join("page.pdf");
        write_pdf(&path, content.as_bytes()).expect("the fixture is written");
        Pdf::new(std::fs::read(&path).expect("the fixture reads back")).expect("hayro opens the fixture")
    }

    fn texts(lines: &[TextLine]) -> Vec<&str> {
        lines.iter().map(|l| l.text.as_str()).collect()
    }

    #[test]
    fn a_line_box_covers_its_text_in_page_points() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = open("BT /F1 24 Tf 72 700 Td (Hello) Tj ET", &dir);
        let lines = page_lines(&pdf, 0).expect("the page reads");
        assert_eq!(texts(&lines), ["Hello"]);
        let [x0, top, x1, bottom] = lines[0].bbox;
        assert!((x0 - 72.0).abs() < 0.5, "starts at the text origin: {x0}");
        // Helvetica: H e l l o is 2.28 em; the last glyph is counted at half an em, so the box is about 2.0 em wide.
        assert!(
            (45.0..65.0).contains(&(x1 - x0)),
            "a 24 pt Hello is about 50 pt wide: {}",
            x1 - x0
        );
        // The baseline is at y = 792 - 700 = 92 from the top; the box holds the glyphs above it and a little below.
        assert!(
            top < 92.0 && bottom > 92.0,
            "the box is around the baseline: {top}..{bottom}"
        );
    }

    #[test]
    fn a_two_column_page_reads_its_left_column_then_its_right() {
        let dir = tempfile::tempdir().expect("a temp dir");
        // Left column at x 72, right column at x 330; each line 14 pt apart, the same rows in both columns.
        let content = "BT /F1 10 Tf 72 700 Td (Left one) Tj 0 -14 Td (Left two) Tj 0 -14 Td (Left three) Tj ET \
                       BT /F1 10 Tf 330 700 Td (Right one) Tj 0 -14 Td (Right two) Tj 0 -14 Td (Right three) Tj ET";
        let pdf = open(content, &dir);
        let lines = page_lines(&pdf, 0).expect("the page reads");
        assert_eq!(
            texts(&lines),
            [
                "Left one",
                "Left two",
                "Left three",
                "Right one",
                "Right two",
                "Right three"
            ],
            "the left column first, each column top to bottom"
        );
        for left in &lines[..3] {
            assert!(left.bbox[2] < 300.0, "a left line stays in its column: {:?}", left.bbox);
        }
        for right in &lines[3..] {
            assert!(
                right.bbox[0] >= 320.0,
                "a right line starts in its column: {:?}",
                right.bbox
            );
        }
    }

    #[test]
    fn a_heading_across_both_columns_is_read_before_the_columns_below_it() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let content = "BT /F1 16 Tf 72 740 Td (A title that spans the full width of the page above both columns) Tj ET \
                       BT /F1 10 Tf 72 700 Td (Left one) Tj 0 -14 Td (Left two) Tj ET \
                       BT /F1 10 Tf 330 700 Td (Right one) Tj 0 -14 Td (Right two) Tj ET";
        let pdf = open(content, &dir);
        let lines = page_lines(&pdf, 0).expect("the page reads");
        assert_eq!(
            texts(&lines),
            [
                "A title that spans the full width of the page above both columns",
                "Left one",
                "Left two",
                "Right one",
                "Right two"
            ]
        );
    }

    #[test]
    fn a_page_out_of_range_is_an_error_with_its_number() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = open("BT /F1 10 Tf 72 700 Td (x) Tj ET", &dir);
        let err = page_lines(&pdf, 3).expect_err("there is no page 4");
        assert!(err.contains("page 4"), "{err}");
    }
}
