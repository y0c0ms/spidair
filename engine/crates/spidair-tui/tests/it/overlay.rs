//! Overlay sizing and placement (Pi `parseSizeValue` / `resolveOverlayLayout`). The `ext_overlay_*` cases are the
//! fork's, re-stated for our API: percentages refer to the area passed in, and an invalid width falls back to Pi's
//! default `min(80, available)`.

use ratatui::layout::Rect;
use serde_json::{Value, json};
use spidair_tui::dialog::{Anchor, Margin, OverlayOptions, SizeValue, overlay_rect};

/// The fork's body area: 100 columns, 20 rows starting at row 2.
const BODY: Rect = Rect::new(0, 2, 100, 20);

#[expect(clippy::unwrap_used, reason = "test helper: bad options should fail loudly")]
fn opts(v: Value) -> OverlayOptions {
    serde_json::from_value(v).unwrap()
}

fn rect(content_height: u16, v: Value) -> Rect {
    overlay_rect(&opts(v), content_height, BODY)
}

#[test]
fn ext_overlay_width_and_anchor_place_the_panel() {
    let top_left = rect(3, json!({"width": 40, "anchor": "top-left"}));
    assert_eq!(top_left, Rect::new(0, 2, 40, 3));
    let bottom_right = rect(3, json!({"width": 40, "anchor": "bottom-right"}));
    assert_eq!((bottom_right.x, bottom_right.width), (60, 40));
    assert_eq!(bottom_right.bottom(), 22);
}

#[test]
fn ext_overlay_max_height_caps_rows() {
    assert_eq!(rect(30, json!({"maxHeight": 5})).height, 5);
    assert_eq!(rect(30, json!({"maxHeight": "50%"})).height, 10);
    assert_eq!(rect(3, json!({"maxHeight": 5})).height, 3, "a cap, not a size");
}

#[test]
fn ext_overlay_fractional_percent_floors() {
    assert_eq!(rect(3, json!({"width": "50.5%"})).width, 50);
    let tall = Rect::new(0, 0, 100, 25);
    let r = overlay_rect(&opts(json!({"maxHeight": "50.5%"})), 30, tall);
    assert_eq!(r.height, 12, "floor(25 * 50.5 / 100)");
}

#[test]
fn ext_overlay_fractional_number_floors() {
    assert_eq!(rect(3, json!({"width": 40.5})).width, 40);
    assert_eq!(rect(30, json!({"maxHeight": 5.9})).height, 5);
}

#[test]
fn ext_overlay_invalid_percent_falls_back() {
    assert_eq!(
        rect(3, json!({"width": "abc%"})).width,
        80,
        "Pi default min(80, available)"
    );
    assert_eq!(
        rect(30, json!({"maxHeight": "abc%"})).height,
        20,
        "content height, kept inside the area"
    );
}

#[test]
fn ext_overlay_unknown_anchor_is_center() {
    let center = rect(3, json!({"width": 40, "anchor": "center"}));
    assert_eq!(center, Rect::new(30, 10, 40, 3));
    assert_eq!(rect(3, json!({"width": 40, "anchor": "sideways"})), center);
    assert_eq!(rect(3, json!({"width": 40, "anchor": 7})), center);
    assert_eq!(rect(3, json!({"width": 40})), center, "default");
}

#[test]
fn parse_size_value_follows_pi() {
    let pct = |digits, scale| Some(SizeValue::Percent { digits, scale });
    let cases = [
        (json!(7), Some(SizeValue::Cells(7))),
        (json!(-3.2), Some(SizeValue::Cells(-4))),
        (json!("50%"), pct(50, 0)),
        (json!("37.5%"), pct(375, 1)),
        (json!("0%"), pct(0, 0)),
        (json!("50"), None),
        (json!("-5%"), None),
        (json!("5.%"), None),
        (json!(".5%"), None),
        (json!(" 5%"), None),
        (json!("1e2%"), None),
        (json!("%"), None),
        (json!(true), None),
        (json!(null), None),
    ];
    for (v, want) in cases {
        assert_eq!(SizeValue::parse(&v), want, "{v}");
    }
}

#[test]
fn percent_floors_with_integer_math() {
    let p = |s: &str, r| SizeValue::parse(&json!(s)).expect(s).resolve(r);
    assert_eq!(p("37.5%", 100), 37);
    assert_eq!(p("37.5%", 7), 2);
    // f64 gives 1000 * 14.3 = 14299.999..., so Pi's float math would floor to 142
    assert_eq!(p("14.3%", 1000), 143);
    assert_eq!(p("100%", u16::MAX), i64::from(u16::MAX));
    assert_eq!(p("33.333333333333333333333333%", 300), 99);
    assert!(
        p("99999999999999999999999999999999999999999%", 10) > 0,
        "saturates, no panic"
    );
}

#[test]
fn every_anchor() {
    let cases = [
        ("top-left", Anchor::TopLeft, 0, 2),
        ("top-center", Anchor::TopCenter, 30, 2),
        ("top-right", Anchor::TopRight, 60, 2),
        ("left-center", Anchor::LeftCenter, 0, 10),
        ("center", Anchor::Center, 30, 10),
        ("right-center", Anchor::RightCenter, 60, 10),
        ("bottom-left", Anchor::BottomLeft, 0, 18),
        ("bottom-center", Anchor::BottomCenter, 30, 18),
        ("bottom-right", Anchor::BottomRight, 60, 18),
    ];
    for (name, anchor, x, y) in cases {
        let o = opts(json!({"width": 40, "anchor": name}));
        assert_eq!(o.anchor, anchor);
        assert_eq!(overlay_rect(&o, 4, BODY), Rect::new(x, y, 40, 4), "{name}");
    }
}

#[test]
fn margins_offsets_and_positions() {
    let o = opts(json!({"width": 40, "anchor": "top-left", "margin": 2}));
    assert_eq!(
        o.margin,
        Margin {
            top: 2,
            right: 2,
            bottom: 2,
            left: 2
        }
    );
    assert_eq!(overlay_rect(&o, 3, BODY), Rect::new(2, 4, 40, 3));
    let o = opts(json!({"width": 40, "anchor": "bottom-right", "margin": {"right": 5, "bottom": 1, "left": -3}}));
    assert_eq!(
        o.margin,
        Margin {
            top: 0,
            right: 5,
            bottom: 1,
            left: 0
        }
    );
    assert_eq!(overlay_rect(&o, 3, BODY), Rect::new(55, 18, 40, 3));
    // width is capped by the margins
    assert_eq!(rect(3, json!({"margin": {"left": 30, "right": 30}})).width, 40);
    // offsets move, then the margins clamp
    assert_eq!(
        rect(3, json!({"width": 40, "offsetX": 5, "offsetY": -2})),
        Rect::new(35, 8, 40, 3)
    );
    assert_eq!(
        rect(
            3,
            json!({"width": 40, "anchor": "top-left", "offsetX": -9, "margin": 1})
        )
        .x,
        1
    );
    // row/col override the anchor: cells, or a percentage of the free space; invalid is center
    assert_eq!(
        rect(4, json!({"width": 40, "row": "100%", "col": 5})),
        Rect::new(5, 18, 40, 4)
    );
    assert_eq!(
        rect(4, json!({"width": 40, "row": 0, "col": "0%", "anchor": "bottom-right"})),
        Rect::new(0, 2, 40, 4)
    );
    assert_eq!(
        rect(4, json!({"width": 40, "row": "xyz", "anchor": "top-left"})),
        Rect::new(0, 10, 40, 4)
    );
    assert_eq!(rect(4, json!({"width": 40, "col": 500})).x, 60, "kept inside");
}

#[test]
fn width_bounds_and_extra_fields() {
    assert_eq!(rect(3, json!({"width": 40, "minWidth": 50})).width, 50);
    assert_eq!(rect(3, json!({"width": 40, "minWidth": 500})).width, 100);
    assert_eq!(rect(3, json!({"width": -4})).width, 1);
    assert_eq!(rect(3, json!({"width": 0, "maxHeight": 0})), Rect::new(49, 11, 1, 1));
    let o = opts(json!({"width": 40, "nonCapturing": true, "visible": null, "minWidth": null}));
    assert_eq!(o.min_width, None);
    assert_eq!(OverlayOptions::default(), opts(json!({})));
}

#[test]
fn tiny_and_zero_areas_stay_inside() {
    let options = [
        json!({}),
        json!({"width": 40, "maxHeight": "50%", "anchor": "bottom-right"}),
        json!({"width": "100%", "margin": 9, "offsetX": -50, "offsetY": 50}),
        json!({"row": "100%", "col": 300, "minWidth": 900}),
        json!({"width": 0, "anchor": "top-left", "margin": {"top": 99}}),
    ];
    let areas = [
        Rect::new(0, 0, 0, 0),
        Rect::new(5, 7, 0, 3),
        Rect::new(5, 7, 3, 0),
        Rect::new(3, 3, 1, 1),
        Rect::new(0, 0, 4, 2),
        Rect::new(10, 1, 13, 5),
        Rect::new(u16::MAX - 2, u16::MAX - 2, 2, 2),
    ];
    for o in options {
        let o = opts(o);
        for area in areas {
            for h in [0, 1, 30, u16::MAX] {
                let r = overlay_rect(&o, h, area);
                assert_eq!(r.intersection(area), r, "{o:?} {area:?} {h}");
                assert!(r.x >= area.x && r.y >= area.y, "{o:?} {area:?} {h}: {r:?}");
            }
        }
    }
    assert_eq!(
        overlay_rect(&opts(json!({})), 3, Rect::new(4, 5, 0, 0)),
        Rect::new(4, 5, 0, 0)
    );
    assert_eq!(
        overlay_rect(&opts(json!({"width": 40})), 30, Rect::new(3, 3, 1, 1)),
        Rect::new(3, 3, 1, 1)
    );
}
