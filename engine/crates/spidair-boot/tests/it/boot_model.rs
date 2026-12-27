//! Parity of the spider model and the boot timeline with Node (`extensions/status-line/spider.ts` and `boot.ts`).
//!
//! The expected pose values come from evaluating `boot.ts` with Node 22 (type stripping, no flags):
//! `node ~/works/tui-review/boot-parity/ref-node.ts` (output saved next to it as `node-output.txt`). The grid text of
//! the two samplers is checked against `node ~/works/tui-review/boot-parity/ref-grid.ts` (`node-grids.txt`).

use insta::assert_snapshot;
use spidair_boot::model::{
    Key, Prim, SpiderState, Tap, boot_sampler, colour_hex, colour_rgb, intro_sampler, spider_key_edged, spider_pixel,
    spider_prims,
};
use spidair_boot::pose::{Pose, duration_ms, pose_at};

const ALL_KEYS: [Key; 15] = [
    Key::Paper,
    Key::Body,
    Key::Edge,
    Key::Leg,
    Key::Knee,
    Key::Spec,
    Key::Spec2,
    Key::Red,
    Key::Glint,
    Key::Eye,
    Key::EyeIris,
    Key::EyeHi,
    Key::Thread,
    Key::Web,
    Key::WebNew,
];

// The sample letters of the grid snapshots (the same letters as ref-grid.ts).
const LETTERS: [(Key, char); 15] = [
    (Key::Paper, 'P'),
    (Key::Body, '#'),
    (Key::Edge, '+'),
    (Key::Leg, 'l'),
    (Key::Knee, 'k'),
    (Key::Spec, 's'),
    (Key::Spec2, 'S'),
    (Key::Red, 'R'),
    (Key::Glint, 'G'),
    (Key::Eye, 'o'),
    (Key::EyeIris, 'i'),
    (Key::EyeHi, 'h'),
    (Key::Thread, '|'),
    (Key::Web, '-'),
    (Key::WebNew, '='),
];

fn letter(rgb: Option<[u8; 3]>) -> char {
    let Some(rgb) = rgb else { return ' ' };
    LETTERS
        .iter()
        .find(|(k, _)| colour_rgb(*k) == rgb)
        .map_or('?', |(_, c)| *c)
}

// The spider grid of the tests: -11..11 by -13..8 in 0.05 steps.
fn spider_grid() -> impl Iterator<Item = (f64, f64)> {
    (0..440).flat_map(|i| (0..420).map(move |j| (f64::from(i) * 0.05 - 11.0, f64::from(j) * 0.05 - 13.0)))
}

fn states() -> [SpiderState; 4] {
    [
        SpiderState::default(),
        SpiderState {
            reach: 0.7,
            pinch: 0.4,
            ..SpiderState::default()
        },
        SpiderState {
            tuck: 0.5,
            tap: Some(Tap { leg: 0, side: -1 }),
            ..SpiderState::default()
        },
        SpiderState {
            glint: true,
            flip: true,
            tap: Some(Tap { leg: 1, side: 1 }),
            reach: 1.0,
            pinch: 0.3,
            ..SpiderState::default()
        },
    ]
}

fn parse_hex(hex: &str) -> [u8; 3] {
    let h = hex.trim_start_matches('#');
    assert_eq!(h.len(), 6, "{hex}");
    [0, 2, 4].map(|i| match u8::from_str_radix(&h[i..i + 2], 16) {
        Ok(v) => v,
        Err(e) => panic!("{hex}: {e}"),
    })
}

#[test]
fn colour_rgb_matches_every_hex() {
    for key in ALL_KEYS {
        assert_eq!(colour_rgb(key), parse_hex(colour_hex(key)), "{key:?}");
    }
    assert_eq!(colour_rgb(Key::Paper), [0x5b, 0x6e, 0xe1]);
    assert_eq!(colour_rgb(Key::Red), [0xe5, 0x48, 0x4d]);
    assert_eq!(colour_hex(Key::Body), "#17181f");
}

#[test]
fn spider_pixel_is_deterministic_and_covers_its_keys() {
    let mut seen = std::collections::HashSet::new();
    for st in states() {
        for (x, y) in spider_grid() {
            let a = spider_key_edged(x, y, &st);
            assert_eq!(a, spider_key_edged(x, y, &st), "({x}, {y})");
            seen.extend(a);
            seen.extend(spider_pixel(x, y, &st));
        }
    }
    for key in [
        Key::Body,
        Key::Edge,
        Key::Leg,
        Key::Red,
        Key::Glint,
        Key::Eye,
        Key::EyeIris,
        Key::EyeHi,
    ] {
        assert!(seen.contains(&key), "{key:?} never drawn");
    }
}

#[test]
fn prims_first_hit_equals_spider_pixel_on_a_grid() {
    for st in states() {
        let prims: Vec<Prim> = spider_prims(&st);
        for (x, y) in spider_grid() {
            let hit = prims.iter().find(|p| p.contains(x, y)).map(Prim::key);
            assert_eq!(hit, spider_pixel(x, y, &st), "state {st:?} at ({x}, {y})");
        }
    }
}

// Node: `node ~/works/tui-review/boot-parity/ref-node.ts`, rows 30. The 2600 ms row is the climb's first frame (the
// hand-over pose, `climbPose(0, 30, loadPose(2600).sy)`), the others are `loadPose`.
#[test]
fn pose_at_matches_node_boot_ts() {
    let node: [(f64, f64, f64, f64, f64, Option<f64>); 9] = [
        (0.0, -16.0, 0.0, 0.0, 0.5, None),
        (700.0, 14.096_599_999_999_999, 0.0, 0.0, 0.25, None),
        (1400.0, 42.44, 0.0, 0.0, 0.0, Some(58.7)),
        (2000.0, 42.44, 1.0, 0.0, 0.0, Some(57.4)),
        (2400.0, 42.44, 1.0, 1.0, 0.0, Some(57.4)),
        (
            2600.0,
            42.386_216_271_215_915,
            1.0,
            1.0,
            0.0,
            Some(56.166_216_271_215_916),
        ),
        (
            3000.0,
            37.768_247_546_949_134,
            1.0,
            1.0,
            0.0,
            Some(51.548_247_546_949_135),
        ),
        (4300.0, -26.0, 1.0, 1.0, 0.0, Some(0.0)),
        (4400.0, -26.0, 1.0, 1.0, 0.0, Some(0.0)),
    ];
    assert_eq!(duration_ms(30), 4300.0);
    for (t, sy, reach, pinch, tuck, sheet) in node {
        let p = pose_at(t, 30);
        let want = Pose {
            sy,
            reach,
            pinch,
            tuck,
            sheet,
        };
        assert!((p.sy - want.sy).abs() < 1e-9, "t {t}: sy {} != {}", p.sy, want.sy);
        assert!((p.reach - reach).abs() < 1e-12, "t {t}: reach");
        assert!((p.pinch - pinch).abs() < 1e-12, "t {t}: pinch");
        assert!((p.tuck - tuck).abs() < 1e-12, "t {t}: tuck");
        match (p.sheet, sheet) {
            (None, None) => {}
            (Some(a), Some(b)) => assert!((a - b).abs() < 1e-9, "t {t}: sheet {a} != {b}"),
            other => panic!("t {t}: sheet {other:?}"),
        }
    }
}

// The pose over the whole timeline at 60 fps: no jumps. The sheet may move with the spider (the climb carries its
// edge with the leg tips), so a sheet step counts only where it moves more than the spider does. The one such step is
// the hand-over at 2600 ms: Node's `climbPose` starts the sheet at the leg tips, 1.2 half-rows above its rest line.
#[test]
fn pose_moves_continuously_at_60_fps() {
    let frame = 1000.0 / 60.0;
    let mut prev = pose_at(0.0, 30);
    let mut t = frame;
    let mut sheet_steps = Vec::new();
    while t <= duration_ms(30) + frame {
        let p = pose_at(t, 30);
        let dsy = (p.sy - prev.sy).abs();
        assert!(dsy < 2.5, "t {t}: sy jumped {} -> {}", prev.sy, p.sy);
        for (name, a, b) in [
            ("reach", prev.reach, p.reach),
            ("pinch", prev.pinch, p.pinch),
            ("tuck", prev.tuck, p.tuck),
        ] {
            assert!((a - b).abs() < 0.2, "t {t}: {name} jumped {a} -> {b}");
        }
        match (prev.sheet, p.sheet) {
            (Some(a), Some(b)) => {
                if (a - b).abs() > dsy + 0.2 {
                    sheet_steps.push((t, a, b));
                }
            }
            (Some(_), None) => panic!("t {t}: the sheet left the screen"),
            _ => {}
        }
        prev = p;
        t += frame;
    }
    assert_eq!(sheet_steps.len(), 1, "steps: {sheet_steps:?}");
    let (t, a, b) = sheet_steps[0];
    assert!(
        (2600.0..2600.0 + frame).contains(&t) || (2600.0 - frame..2600.0).contains(&t),
        "hand-over at {t}"
    );
    assert!((1.0..1.5).contains(&(a - b)), "hand-over step {a} -> {b}");
    assert_eq!(pose_at(duration_ms(30), 30).sheet, Some(0.0));
}

// The welcome scene at 1200 ms, and the boot scene at 1700 ms (`loadPose`, 40 columns): the Node grids of
// ref-grid.ts. Sample points are the left column edges at the half-row centres.
#[test]
fn intro_sampler_frame_at_1200_ms() {
    let f = intro_sampler(1200.0);
    assert_snapshot!(grid(&f, 34, 30));
}

#[test]
fn boot_sampler_frame_at_1700_ms() {
    let pose = pose_at(1700.0, 30);
    let f = boot_sampler(&pose, 40);
    assert_snapshot!(grid(&f, 40, 60));
}

fn grid(f: &impl Fn(f64, f64) -> Option<[u8; 3]>, cols: u16, half_rows: u16) -> String {
    let mut out = String::new();
    for r in 0..half_rows {
        for c in 0..cols {
            out.push(letter(f(f64::from(c), f64::from(r) + 0.5)));
        }
        out.push('\n');
    }
    out
}
