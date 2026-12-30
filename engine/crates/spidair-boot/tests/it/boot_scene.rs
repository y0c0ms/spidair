//! The boot animation: the painted scene at fixed times (snapshots), and the continuity of the pose timeline.

use std::f64::consts::FRAC_PI_2;

use insta::assert_snapshot;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use spidair_boot::glyph::GlyphTier;
use spidair_boot::model::{Key, colour_rgb};
use spidair_boot::pose::{CLIMB_MS, DROP_MS, PINCH_MS, Pose, REACH_MS, TUG_HALF_ROWS, TUG_MS, duration_ms, pose_at};
use spidair_boot::scene::{paint, paint_with};
use spidair_theme::Theme;

/// The terminal these snapshots are drawn for: truecolour, quadrant glyphs (whatever the test runner's terminal is).
fn env(key: &str) -> Option<String> {
    match key {
        "COLORTERM" => Some("truecolor".to_owned()),
        "SPIDAIR_GLYPHS" => Some("quadrant".to_owned()),
        _ => None,
    }
}

/// A palette colour of the spider as the painter draws it.
fn rgb(key: Key) -> Color {
    let [r, g, b] = colour_rgb(key);
    Color::Rgb(r, g, b)
}

const FRAME_MS: f64 = 1000.0 / 60.0;
/// Where the climb starts on the timeline.
const CLIMB_START_MS: f64 = DROP_MS + REACH_MS + PINCH_MS + TUG_MS;

fn painted(cols: u16, rows: u16, t_ms: f64) -> (Buffer, u16) {
    let mut buf = Buffer::empty(Rect::new(0, 0, cols, rows));
    let n = paint_with(&mut buf, &pose_at(t_ms, rows), &Theme::default(), &env, GlyphTier::Nerd);
    (buf, n)
}

// The symbols of the buffer, one line per row, with the number of painted rows first.
fn text(cols: u16, rows: u16, t_ms: f64) -> String {
    let (buf, n) = painted(cols, rows, t_ms);
    let mut out = format!("painted rows: {n}\n");
    for y in 0..rows {
        let line: String = (0..cols).map(|x| buf[(x, y)].symbol()).collect();
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[test]
fn snapshots_100x30() {
    for t in [0_u32, 300, 700, 1300, 1600, 2000, 2400] {
        assert_snapshot!(format!("100x30_t{t:04}"), text(100, 30, f64::from(t)));
    }
}

#[test]
fn snapshots_60x20() {
    for t in [0_u32, 300, 700, 1300, 1600, 2000, 2400] {
        assert_snapshot!(format!("60x20_t{t:04}"), text(60, 20, f64::from(t)));
    }
}

#[test]
fn snapshots_40x12() {
    for t in [0_u32, 300, 700, 1300, 1600, 2000, 2400] {
        assert_snapshot!(format!("40x12_t{t:04}"), text(40, 12, f64::from(t)));
    }
}

// Largest change of each pose value between two frames, sampled every frame of the timeline. The sheet only counts
// once it is on screen in both frames (it appears from below the bottom row).
fn frame_steps(rows: u16) -> (f64, f64, Pose) {
    let mut t = 0.0;
    let mut prev = pose_at(0.0, rows);
    let (mut max_sy, mut max_other) = (0.0_f64, 0.0_f64);
    let mut max_sheet = 0.0_f64;
    let mut prev_t = 0.0;
    let mut last = prev;
    while t <= duration_ms(rows) + FRAME_MS {
        t += FRAME_MS;
        let p = pose_at(t, rows);
        max_sy = max_sy.max((p.sy - prev.sy).abs());
        max_other = max_other
            .max((p.reach - prev.reach).abs())
            .max((p.pinch - prev.pinch).abs());
        max_other = max_other.max((p.tuck - prev.tuck).abs());
        // The grab -> climb handover steps the sheet by a row fraction: Node's climbPose sets the edge to
        // min(sheetRest, sy + TIP) at once, and the grab holds it at sheetRest. The parity floor keeps that step.
        let handover = prev_t < CLIMB_START_MS && t >= CLIMB_START_MS;
        if let (Some(a), Some(b)) = (prev.sheet, p.sheet)
            && !handover
        {
            max_sheet = max_sheet.max((b - a).abs());
        }
        prev_t = t;
        prev = p;
        last = p;
    }
    (max_sy.max(max_sheet), max_other, last)
}

#[test]
fn pose_moves_continuously() {
    for rows in [12_u16, 30, 60] {
        let (max_move, max_fields, _) = frame_steps(rows);
        // Peak speeds: the cubic drop, the climb (leaves at full speed) and the tug. Bounded by the distances.
        let drop = pose_at(DROP_MS, rows).sy - pose_at(0.0, rows).sy;
        let climb = pose_at(CLIMB_START_MS, rows).sy - pose_at(duration_ms(rows), rows).sy;
        let peak_sy = (3.1 * drop / DROP_MS)
            .max(FRAC_PI_2 * climb / CLIMB_MS)
            .max(std::f64::consts::PI * TUG_HALF_ROWS / TUG_MS);
        let bound = 1.2 * FRAME_MS * peak_sy + 0.01;
        assert!(
            max_move <= bound,
            "rows {rows}: moved {max_move} in a frame, bound {bound}"
        );
        // The reach, pinch and tuck ease over 200 ms or more: at most a fraction of a unit per frame.
        assert!(max_fields < 0.2, "rows {rows}: a field moved {max_fields} in a frame");
    }
}

#[test]
fn sheet_never_moves_down_during_the_climb() {
    for rows in [12_u16, 30, 60] {
        let mut t = CLIMB_START_MS;
        let mut prev = pose_at(t, rows);
        assert!(prev.sheet.is_some(), "the sheet is on screen when the climb starts");
        while t <= duration_ms(rows) + FRAME_MS {
            t += FRAME_MS;
            let p = pose_at(t, rows);
            assert!(
                p.sy <= prev.sy + 1e-9,
                "rows {rows} t {t}: spider moved down during the climb"
            );
            match (prev.sheet, p.sheet) {
                (Some(a), Some(b)) => assert!(b <= a + 1e-9, "rows {rows} t {t}: sheet moved down {a} -> {b}"),
                (_, sheet) => panic!("rows {rows} t {t}: the sheet left the screen ({sheet:?})"),
            }
            prev = p;
        }
    }
}

#[test]
fn end_pose_reveals_everything() {
    for rows in [12_u16, 30] {
        let end = pose_at(duration_ms(rows), rows);
        assert_eq!(end.sheet, Some(0.0));
        assert_eq!(pose_at(duration_ms(rows) + 1000.0, rows), end);
        // Nothing is painted: the caller shows the whole UI, the buffer is left as it was.
        let mut buf = Buffer::filled(Rect::new(0, 0, 40, rows), ratatui::buffer::Cell::new("x"));
        assert_eq!(paint(&mut buf, &end, &Theme::default(), GlyphTier::Nerd), 0);
        assert!((0..40).all(|x| buf[(x, 0)].symbol() == "x"));
    }
}

#[test]
fn sheet_edge_is_the_paper_strip() {
    let theme = Theme::default();
    let pose = Pose {
        sy: 6.0,
        reach: 1.0,
        pinch: 1.0,
        tuck: 0.0,
        sheet: Some(20.0),
    };
    let mut buf = Buffer::empty(Rect::new(0, 0, 40, 20));
    // Rows 0..=10 are painted: the edge is the row of the sheet's top line (20 half-rows = row 10).
    assert_eq!(paint_with(&mut buf, &pose, &theme, &env, GlyphTier::Nerd), 11);
    let edge = &buf[(0, 10)];
    let paper = rgb(Key::Paper);
    assert!(
        edge.fg == paper || edge.bg == paper,
        "the edge cell holds the sheet's colour: {edge:?}"
    );
}

#[test]
fn edge_row_holds_the_sheet_strip_at_every_sheet_position() {
    // The strip is on the last painted row at every position of the climb, once it covers a whole half-row of that row.
    // Quadrant cells show the strip only where it wins the cell's two colours, so the test asks for one strip cell, not
    // one in every cell. (A sheet edge in [2k + 1.65, 2k + 2) used to leave the strip out, with the base drawn there.)
    for rows in [12_u16, 30, 60] {
        let mut t = 0.0;
        // Every 20 ms: 3 frames of the 60 fps timeline per sample keeps the sweep quick in debug builds.
        while t <= duration_ms(rows) {
            assert_edge_strip(rows, t);
            t += 20.0;
        }
    }
}

// The edge row of the frame at `t` holds the strip, when the strip is on screen and covers a whole half-row of it.
fn assert_edge_strip(rows: u16, t: f64) {
    let theme = Theme::default();
    let pose = pose_at(t, rows);
    // A strip that starts below the last row is not on screen (the sheet has not arrived yet).
    let Some(s) = pose.sheet.filter(|s| *s > 0.0 && *s + 0.35 < f64::from(rows) * 2.0) else {
        return;
    };
    let mut buf = Buffer::empty(Rect::new(0, 0, 40, rows));
    let n = paint_with(&mut buf, &pose, &theme, &env, GlyphTier::Nerd);
    assert!(n >= 1 && n <= rows, "rows {rows} t {t}: {n} painted");
    let edge = n - 1;
    // How much of the edge cell the strip covers, in half-rows: a sliver is below what a cell can show.
    let cover = (f64::from(2 * edge + 2)).min(s + 0.7) - f64::from(2 * edge).max(s);
    if cover < 1.0 {
        return;
    }
    let paper = rgb(Key::Paper);
    let is_strip = |x: u16| buf[(x, edge)].fg == paper || buf[(x, edge)].bg == paper;
    assert!(
        (0..40).any(is_strip),
        "rows {rows} t {t} sheet {s}: the edge row {edge} has no strip"
    );
}

#[test]
fn pi_reads_as_a_red_bar_with_its_legs_under_it() {
    // The red π on the abdomen at 100x30, the spider hanging at the bottom of the drop: a bar of several cells, with
    // more red under it (the curled foot and the legs). Quadrant cells merge the two legs at this size (Node's renderer
    // does too), so the test asserts the bar and the red below it, not two separate legs.
    let (buf, _) = painted(100, 30, 800.0);
    let red = rgb(Key::Red);
    let is_red = |x: u16, y: u16| buf[(x, y)].fg == red || buf[(x, y)].bg == red;
    // The longest run of red cells on each row.
    let longest = |y: u16| {
        let (mut best, mut run) = (0_u16, 0_u16);
        for x in 0..100 {
            run = if is_red(x, y) { run + 1 } else { 0 };
            best = best.max(run);
        }
        best
    };
    let bar = (0..30)
        .find(|&y| longest(y) >= 3)
        .expect("the π has a bar of several cells");
    assert!(
        (bar + 1..(bar + 4).min(30)).any(|y| (0..100).any(|x| is_red(x, y))),
        "red cells under the bar (the π's foot and legs)"
    );
}

#[test]
fn active_span_is_boot_ts_activespan() {
    use spidair_boot::scene::active_span;
    // The sheet at row 10 (half-rows 20..), the spider centred at half-row 6 on a 100-column screen (cx = 50).
    let pose = Pose {
        sy: 6.0,
        sheet: Some(20.0),
        ..Pose::default()
    };
    let span = active_span(&pose, 100);
    assert_eq!(span(0), Some((37, 64)), "the spider's band (cx - 13 .. cx + 14)");
    assert_eq!(span(10), Some((0, 100)), "the sheet edge row is the whole row");
    assert_eq!(span(11), None, "below the sheet nothing is drawn");
    // Above the screen (the first frame) nothing is drawn: no flash before the drop.
    let above = Pose {
        sy: -36.0,
        ..Pose::default()
    };
    let span = active_span(&above, 100);
    assert!((0..30).all(|r| span(r).is_none()));
}
