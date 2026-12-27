//! Pose timeline of the boot animation: where the spider and the sheet are at a given time. A port of
//! `extensions/status-line/boot.ts` (`loadPose`, `strain`, `climbPose`, `BOOT`), with the Node timings.
//!
//! The parity timeline (ms from the start; Node's `BOOT` with `holdMs` 0):
//! - `0..1400` drop: the spider falls head-down on its silk from above the screen to the bottom, with a 3% overshoot.
//!   The sheet peeks in from 1100 ms.
//! - `1400..2000` reach: the front legs stretch towards the sheet edge.
//! - `2000..2400` pinch: the legs close on the sheet edge.
//! - `2400..2600` tug: the grab holds and heaves with Node's strain curve (one tug, `tugMs`).
//! - `2600..4300` climb: the spider goes up at Node's climb easing, and the sheet edge follows the leg tips until it
//!   leaves the top of the screen. This is 1700 ms from the grab pose. Node's `climbMsFrom` would give 1698.7 ms from
//!   this grab; the parity floor fixes 1700 ms, so the climb differs from Node by at most 1.3 ms of timing.
//!
//! That is the timeline at its own pace. A start plays it only as long as the app loads ([`pose_while`]): the grab holds
//! while the app is not ready, and from the moment it is, the rest is over in [`ENDING_MS`].
//!
//! Total: [`duration_ms`] = 4300 ms, for every terminal size. Units: half-rows (a cell is two half-rows).
//! Node does not reach the climb on its own: the launcher waits for Pi; the parity floor starts the climb at 2600 ms.

use std::f64::consts::PI;

/// The drop from above the screen to the bottom, in ms (`BOOT.dropMs`).
pub const DROP_MS: f64 = 1400.0;
/// The front legs reach towards the sheet edge, in ms (`BOOT.reachMs`).
pub const REACH_MS: f64 = 600.0;
/// The front legs close on the sheet edge, in ms (`BOOT.pinchMs`).
pub const PINCH_MS: f64 = 400.0;
/// The grab's first tug, in ms (`BOOT.tugMs`).
pub const TUG_MS: f64 = 200.0;
/// The climb, in ms (`BOOT.climbMs`).
pub const CLIMB_MS: f64 = 1700.0;
/// When the launcher ends and the climb starts, in ms: the label is drawn before it (`loadFrame`), never in the climb.
pub const LAUNCH_MS: f64 = DROP_MS + REACH_MS + PINCH_MS + TUG_MS;
/// The strain heave amplitude in half-rows (`STRAIN_HALF_ROWS`), for the tests of `boot_scene.rs`. The grab does not
/// read it: [`pose_at`] heaves with the strain curve, which peaks at this value.
pub const TUG_HALF_ROWS: f64 = 0.9;
/// When the legs have the sheet edge, in ms: a start that is still loading holds here, heaving, until the app is ready.
pub const GRAB_MS: f64 = DROP_MS + REACH_MS + PINCH_MS;
/// How long what is left of the timeline takes once the app is ready, in ms: the drop, the grab and the climb go by faster,
/// or, after a hold, the climb alone. Long enough to read as one movement, short enough not to be a wait.
pub const ENDING_MS: f64 = 700.0;
/// Drawing scale of the spider: spider units to half-rows (and to columns). `SCALE` in `boot.ts`.
pub const SCALE: f64 = 1.3;

/// The sheet peeks in this long before the drop ends (`PEEK_MS` in `boot.ts`, 300 ms).
const PEEK_MS: f64 = 300.0;
/// Closed front-leg tips, below the spider centre, in half-rows (head-down).
const TIP: f64 = 10.6 * SCALE;
/// The spider centre at the top of the drop, in half-rows (above the screen).
const TOP: f64 = -16.0;
/// How far the sheet peeks below its rest line before the grab, in half-rows.
const PEEK_HALF_ROWS: f64 = 2.6;
/// Half-rows the body heaves while it holds the edge (`STRAIN_HALF_ROWS`).
const STRAIN_HALF_ROWS: f64 = 0.9;
/// Period of the strain heave, in ms (`STRAIN_PERIOD_MS`).
const STRAIN_PERIOD_MS: f64 = 1400.0;
/// Ease-in of the strain heave, in ms (the `500` in `strain`).
const STRAIN_EASE_MS: f64 = 500.0;

/// The spider and sheet at one instant.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pose {
    /// Spider centre in half-rows from the top. A cell is two half-rows.
    pub sy: f64,
    /// How far the front legs reach towards the sheet edge.
    pub reach: f64,
    /// How tightly the legs pinch the body.
    pub pinch: f64,
    /// How far the body is tucked up.
    pub tuck: f64,
    /// Sheet edge in half-rows from the top. `None` when the sheet is not on screen.
    pub sheet: Option<f64>,
}

/// Total duration of the timeline in milliseconds: 4300 on every terminal size.
pub fn duration_ms(_rows: u16) -> f64 {
    DROP_MS + REACH_MS + PINCH_MS + TUG_MS + CLIMB_MS
}

/// The pose at `t_ms` milliseconds into the timeline, for a terminal of `rows` rows. Before 0 it is Node's pre-start
/// pose (above the screen, no sheet); from the end on it is the end pose (the sheet gone past the top: the UI shows).
pub fn pose_at(t_ms: f64, rows: u16) -> Pose {
    let r = f64::from(rows);
    let t1 = DROP_MS;
    let t2 = t1 + REACH_MS;
    let t3 = t2 + PINCH_MS;
    let t4 = t3 + TUG_MS;
    if t_ms < 0.0 {
        return Pose {
            sy: TOP - 20.0,
            ..Pose::default()
        };
    }
    if t_ms < t1 {
        drop_pose(t_ms, r)
    } else if t_ms < t2 {
        reach_pose(t_ms - t1, r)
    } else if t_ms < t3 {
        pinch_pose(t_ms - t2, r)
    } else if t_ms < t4 {
        grab_pose(t_ms - t3, r)
    } else {
        // The climb starts where the grab left the spider (`loadPose` at the hand-over), not at the bottom.
        climb_pose(t_ms - t4, r, grab_pose(TUG_MS, r).sy)
    }
}

/// The pose `t_ms` into a start whose app was ready at `ready` ms (`None`: it is still loading), and whether the launcher
/// still holds the screen (the app shows under the sheet edge from the climb on). `None` when the start is over.
pub fn pose_while(t_ms: f64, ready: Option<f64>, rows: u16) -> Option<(Pose, bool)> {
    let r = f64::from(rows);
    let Some(ready) = ready else {
        let pose = if t_ms < GRAB_MS {
            pose_at(t_ms, rows)
        } else {
            grab_pose(t_ms - GRAB_MS, r)
        };
        return Some((pose, true));
    };
    let done = (t_ms - ready) / ENDING_MS;
    if done >= 1.0 {
        return None;
    }
    if ready < LAUNCH_MS {
        let at = lerp(ready, duration_ms(rows), done);
        return Some((pose_at(at, rows), at < LAUNCH_MS));
    }
    let held = grab_pose(ready - GRAB_MS, r).sy;
    Some((climb_pose(done * CLIMB_MS, r, held), false))
}

// The drop: `inout` to a 3% overshoot, then settle back on the thread. The sheet peeks in near the end.
fn drop_pose(t: f64, rows: f64) -> Pose {
    let u = t / DROP_MS;
    let progress = inout(u) * 1.03 - 0.03 * smooth((u - 0.82) / 0.18);
    Pose {
        sy: lerp(TOP, bottom(rows), progress),
        tuck: 0.5 * (1.0 - smooth(u)),
        sheet: (t > DROP_MS - PEEK_MS).then(|| peek(t, rows)),
        ..Pose::default()
    }
}

// The legs stretch out; the sheet is still settling into its peek.
fn reach_pose(dt: f64, rows: f64) -> Pose {
    Pose {
        sy: bottom(rows),
        reach: smooth(dt / REACH_MS),
        sheet: Some(peek(DROP_MS + dt, rows)),
        ..Pose::default()
    }
}

// The legs close on the sheet edge.
fn pinch_pose(dt: f64, rows: f64) -> Pose {
    Pose {
        sy: bottom(rows),
        reach: 1.0,
        pinch: smooth(dt / PINCH_MS),
        sheet: Some(sheet_rest(rows)),
        ..Pose::default()
    }
}

// The grab holds: `loadPose`'s strain heave, from the moment the pinch ends (`dt` from there).
fn grab_pose(dt: f64, rows: f64) -> Pose {
    Pose {
        sy: bottom(rows) - strain(dt),
        reach: 1.0,
        pinch: 1.0,
        sheet: Some(sheet_rest(rows)),
        ..Pose::default()
    }
}

// The climb (`climbPose` with `climbMs` = 1700 and `fromSy` the grab): ease in, then leave at full speed. The sheet
// edge follows the leg tips up until it leaves the top of the screen; from then on it is 0 (all UI).
fn climb_pose(t: f64, rows: f64, from_sy: f64) -> Pose {
    let u = t / CLIMB_MS;
    let eased = 1.0 - (u.clamp(0.0, 1.0) * PI / 2.0).cos();
    let sy = lerp(from_sy, CLIMB_TOP, eased);
    let sheet = if u >= 1.0 {
        0.0
    } else {
        sheet_rest(rows).min(sy + TIP).max(0.0)
    };
    Pose {
        sy,
        reach: 1.0,
        pinch: 1.0,
        sheet: Some(sheet),
        ..Pose::default()
    }
}

/// Where the spider leaves the screen on the climb, in half-rows (`top() - 10`).
const CLIMB_TOP: f64 = TOP - 10.0;

// The sheet edge while it peeks in: below its rest line, rising onto it as the legs reach (`peek`; the 600 is Node's).
fn peek(t: f64, rows: f64) -> f64 {
    sheet_rest(rows) + PEEK_HALF_ROWS * (1.0 - smooth((t - DROP_MS + PEEK_MS) / 600.0))
}

// Half-rows the body heaves while it holds the edge: eased in from 0, then a slow continuous sine.
fn strain(dt: f64) -> f64 {
    if dt <= 0.0 {
        return 0.0;
    }
    let in_ease = smooth((dt / STRAIN_EASE_MS).min(1.0));
    in_ease * STRAIN_HALF_ROWS * 0.5 * (1.0 - (2.0 * PI * dt / STRAIN_PERIOD_MS).cos())
}

// Spider centre when it hangs at the bottom of the screen (`bottom`).
fn bottom(rows: f64) -> f64 {
    rows * 2.0 - 3.0 - 11.2 * SCALE
}

// Sheet edge at rest, just above the bottom row (`sheetRest`).
fn sheet_rest(rows: f64) -> f64 {
    rows * 2.0 - 2.6
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

// Smoothstep-like in-out curve, clamped to 0..1 (`smooth`).
fn smooth(v: f64) -> f64 {
    let x = v.clamp(0.0, 1.0);
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

// Cubic in-out, clamped to 0..1 (`inout`).
fn inout(u: f64) -> f64 {
    let x = u.clamp(0.0, 1.0);
    if x < 0.5 {
        4.0 * x * x * x
    } else {
        1.0 - (-2.0 * x + 2.0).powi(3) / 2.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_and_end_poses() {
        let start = pose_at(0.0, 30);
        assert_eq!(start.sheet, None);
        let end = pose_at(duration_ms(30), 30);
        assert_eq!(end.sheet, Some(0.0));
        assert_eq!(pose_at(duration_ms(30) + 5000.0, 30), end);
    }

    /// Every step of a start is a small one: nothing jumps when the app gets ready, whenever that is.
    #[test]
    fn the_movement_is_unbroken_whenever_the_app_gets_ready() {
        for ready in [0.0, 300.0, 1400.0, 2300.0, 2599.0, 2600.0, 3100.0, 9000.0] {
            let at = |t: f64| pose_while(t, (t >= ready).then_some(ready), 30);
            let mut last = at(0.0).expect("a start has a first pose").0;
            let mut t = 0.0;
            while let Some((pose, launching)) = at(t) {
                // The whole timeline in 700 ms: the drop's 58 half-rows go by at 12 a frame at their fastest.
                assert!(
                    (pose.sy - last.sy).abs() < 13.0,
                    "ready {ready}, {t}: {last:?} to {pose:?}"
                );
                assert!(
                    !launching || pose.sheet.is_none_or(|s| s > 50.0),
                    "the app is under the sheet only"
                );
                last = pose;
                t += 16.0;
            }
            assert!(
                (t - ready - ENDING_MS).abs() < 17.0,
                "over {ENDING_MS} ms after it is ready: {ready}, {t}"
            );
        }
    }

    #[test]
    fn a_start_that_loads_holds_the_edge_and_keeps_moving() {
        let hold = |t: f64| pose_while(t, None, 30).expect("it holds").0;
        assert_eq!(hold(1000.0), pose_at(1000.0, 30), "the drop at its own pace");
        let heights: Vec<f64> = (0..20).map(|k| hold(20_000.0 + 100.0 * f64::from(k)).sy).collect();
        assert!(heights.windows(2).all(|w| (w[0] - w[1]).abs() > 1e-4), "{heights:?}");
        assert!(heights.iter().all(|y| (y - heights[0]).abs() < 1.0));
    }

    #[test]
    fn duration_is_the_node_timeline() {
        assert_eq!(duration_ms(30), 4300.0);
    }
}
