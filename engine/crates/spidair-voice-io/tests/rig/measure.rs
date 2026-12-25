//! The P2 measurement (run by hand, headless, rig only): the ERLE after convergence on the simulated path (30 echo-only
//! runs at room gains -6 to +6 dB, and 10 fresh canceller starts), and the helper's CPU share during the runs. It writes
//! the numbers to `SPIDAIR_VOICE_METRICS_OUT` (default `~/works/voice-metrics-p2-20261220.json`). No audio and no text
//! are written. Run: `cargo nextest run -p spidair-voice-io --run-ignored only measure`.

use super::{Rig, WAIT, fixtures, open_cmd};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Echo-only runs over the gain sweep.
const GAIN_RUNS: u32 = 30;
/// Fresh canceller starts, each a new helper process at the design's gain.
const FRESH_RUNS: u32 = 10;
/// The probe tone length of a run (design 4.2 examples).
const TONE_MS: u32 = 1500;
/// Linux `USER_HZ`: the unit of the CPU time in /proc (checked with `getconf CLK_TCK`).
const CLK_TCK: f64 = 100.0;

/// One run: the ERLE of its probe, the helper's CPU ticks, and its wall time in seconds.
struct Run {
    erle: f64,
    cpu_ticks: u64,
    wall_s: f64,
}

/// The helper's CPU time in clock ticks (utime + stime) from /proc/<pid>/stat.
fn cpu_ticks(pid: u32) -> u64 {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return 0;
    };
    // The fields after the command name: state is field 3, so utime (14) and stime (15) are at 11 and 12.
    let after = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
    let fields: Vec<&str> = after.split_whitespace().collect();
    let field = |i: usize| fields.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    field(11) + field(12)
}

fn one_run(dir: &Path, gain_db: f64, room_seed: u64) -> Run {
    let mic = fixtures::write_wav(
        &dir.join("room.wav"),
        &fixtures::room_noise(4000, 0.0056, 61),
        fixtures::RATE,
    );
    let started = Instant::now();
    let mut rig = Rig::start_with_env(
        dir,
        &[
            ("SPIDAIR_RIG_ECHO_GAIN_DB", format!("{gain_db}")),
            ("SPIDAIR_RIG_ROOM_SEED", room_seed.to_string()),
        ],
    );
    rig.send(&open_cmd(&json!({
        "mic_file": mic.display().to_string(),
        "reference_map": "aux"
    })));
    assert!(rig.wait_for("ready", WAIT).is_some(), "no ready\n{}", Rig::stderr(dir));
    rig.send(&json!({"cmd": "probe", "tone_ms": TONE_MS}));
    let result = rig
        .wait_for("probe_result", WAIT)
        .unwrap_or_else(|| panic!("no probe_result\n{}", Rig::stderr(dir)));
    let erle = result["erle_db"].as_f64().unwrap_or(f64::NAN);
    let ticks = cpu_ticks(rig.pid());
    assert!(rig.finish(WAIT), "the helper did not exit after close");
    Run {
        erle,
        cpu_ticks: ticks,
        wall_s: started.elapsed().as_secs_f64(),
    }
}

/// The min and the median of a set (the median of an even set is the mean of the middle two).
fn min_median(values: &[f64]) -> (f64, f64) {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    let median = if n % 2 == 1 {
        sorted[n / 2]
    } else {
        f64::midpoint(sorted[n / 2 - 1], sorted[n / 2])
    };
    (sorted.first().copied().unwrap_or(f64::NAN), median)
}

fn output_path() -> PathBuf {
    std::env::var_os("SPIDAIR_VOICE_METRICS_OUT").map_or_else(
        || {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
            home.join("build/voice-metrics-p2-20261220.json")
        },
        PathBuf::from,
    )
}

#[test]
#[ignore = "a measurement, run by hand: it takes about 3 minutes and writes the metrics file"]
fn measure_p2_erle_and_cpu() {
    let root = tempfile::tempdir().expect("a temp folder");
    let gains: Vec<f64> = (0..GAIN_RUNS)
        .map(|i| -6.0 + 12.0 * f64::from(i) / f64::from(GAIN_RUNS - 1))
        .collect();
    let mut sweep = Vec::new();
    for (i, gain) in gains.iter().enumerate() {
        let dir = root.path().join(format!("gain-{i}"));
        std::fs::create_dir_all(&dir).expect("create a run folder");
        sweep.push((*gain, one_run(&dir, *gain, 1)));
    }
    let mut fresh = Vec::new();
    for i in 0..FRESH_RUNS {
        let dir = root.path().join(format!("fresh-{i}"));
        std::fs::create_dir_all(&dir).expect("create a run folder");
        fresh.push(one_run(&dir, 0.0, 100 + u64::from(i)));
    }

    let sweep_erle: Vec<f64> = sweep.iter().map(|(_, r)| r.erle).collect();
    let fresh_erle: Vec<f64> = fresh.iter().map(|r| r.erle).collect();
    let all_erle: Vec<f64> = sweep_erle.iter().chain(&fresh_erle).copied().collect();
    let (sweep_min, sweep_median) = min_median(&sweep_erle);
    let (fresh_min, fresh_median) = min_median(&fresh_erle);
    let (all_min, all_median) = min_median(&all_erle);
    let runs: Vec<&Run> = sweep.iter().map(|(_, r)| r).chain(fresh.iter()).collect();
    #[expect(clippy::cast_precision_loss, reason = "CPU ticks of a few seconds, far below 2^53")]
    let cpu_s: f64 = runs.iter().map(|r| r.cpu_ticks as f64 / CLK_TCK).sum();
    let wall_s: f64 = runs.iter().map(|r| r.wall_s).sum();
    let cpu_share = 100.0 * cpu_s / wall_s;

    let doc = json!({
        "date": "2026-12-20",
        "stage": "P2 rig",
        "build_profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "room_seed": "sweep 1; fresh starts 100 to 109 (each start a new room tail and noise)",
        "canceller": "software NLMS (4096 taps), in process; PipeWire module not in the run",
        "probe": { "tone_ms": TONE_MS, "window_ms": "40% to 90% of the tone", "pass_db": 20, "target_db": 25 },
        "echo_only_gain_sweep": {
            "runs": GAIN_RUNS,
            "gains_db": gains,
            "erle_db": sweep_erle,
            "min_db": sweep_min,
            "median_db": sweep_median,
        },
        "fresh_starts": {
            "runs": FRESH_RUNS,
            "erle_db": fresh_erle,
            "min_db": fresh_min,
            "median_db": fresh_median,
        },
        "all_runs": { "runs": GAIN_RUNS + FRESH_RUNS, "min_db": all_min, "median_db": all_median },
        "helper_cpu": { "share_percent": cpu_share, "clock_tck": CLK_TCK, "wall_s": wall_s },
    });
    let path = output_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create the metrics folder");
    }
    std::fs::write(&path, serde_json::to_string_pretty(&doc).expect("encode the metrics")).expect("write the metrics");
    eprintln!("metrics written to {}", path.display());
    eprintln!("ERLE min {all_min:.1} dB, median {all_median:.1} dB; helper CPU {cpu_share:.2} %");
}
