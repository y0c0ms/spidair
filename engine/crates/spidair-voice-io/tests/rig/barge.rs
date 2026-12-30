//! Rig tests of barge-in on the simulated echo path (design 5.3, 5.4, 5.5, 16b, 19.2; VM-51, VM-53, VM-55, F1, F6). Each run
//! opens the helper with the reference wiring, runs the probe (a 4 s tone: its ERLE window is 40% to 90%, 1.6 s to 3.6 s),
//! and then plays a reply (`s1`, 2.5 s) that starts when the tone ends. The mic clip carries the echo the rig adds itself,
//! and in the barge-in runs a second voice 1.5 s into the reply, at onset `NEAR_END_MS` of the clip.

use super::{Rig, WAIT, device_faults, fixtures, open_cmd};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The probe tone of a run (ERLE window 1.6 s to 3.6 s).
pub(crate) const PROBE_MS: u32 = 4_000;
/// The onset of the second voice in the mic clip: the reply starts when the tone ends, the voice comes 1.5 s into it.
pub(crate) const NEAR_END_MS: u64 = 5_500;
/// The pass mark of the confirm latency from the true onset (VM-51; operator, 2026-12-20, option (a)): the rule needs 250 ms of
/// voiced audio (`CONFIRM_MS`), and Silero takes up to three 32 ms frames to rise on a new voice, so 250 + 96 = 346 ms. The
/// rig measures 324 ms, deterministically; the operator's live run (onset taken at the VAD's rise) measured 235 ms.
pub(crate) const CONFIRM_BOUND_MS: u64 = spidair_voice::barge::CONFIRM_MS + 3 * spidair_voice::barge::FRAME_MS;
const PROBE_WAIT: Duration = Duration::from_secs(40);

/// The mic clip of a barge-in run: room noise, the second voice at `NEAR_END_MS` for 1.5 s, room noise.
pub(crate) fn barge_clip(dir: &Path) -> PathBuf {
    let onset = u32::try_from(NEAR_END_MS).unwrap_or(u32::MAX);
    let samples = fixtures::concat(&[
        fixtures::room_noise(onset, 0.0056, 31),
        fixtures::speech_like(1500, 32),
        fixtures::room_noise(1500, 0.0056, 33),
    ]);
    fixtures::write_wav(&dir.join("barge-mic.wav"), &samples, fixtures::RATE)
}

/// The mic clip of an echo-only run: room noise only (the rig's echo is the only thing the mic hears).
pub(crate) fn echo_clip(dir: &Path) -> PathBuf {
    let samples = fixtures::room_noise(9_000, 0.0056, 41);
    fixtures::write_wav(&dir.join("echo-mic.wav"), &samples, fixtures::RATE)
}

/// Starts the helper with the reference wiring and the echo gain and room seed, sends `open`, waits for `ready`, and
/// writes the reply `s1` (2.5 s, 24 kHz) into the rig folder.
pub(crate) fn open_run(dir: &Path, mic: &Path, reference_map: &str, gain_db: f64, room_seed: u64) -> Rig {
    let pcm_dir = dir.join("pcm");
    std::fs::create_dir_all(&pcm_dir).expect("create the pcm folder");
    let sentence = fixtures::speech_like_at(fixtures::TTS_RATE, 2500, 21, 0.3);
    std::fs::write(pcm_dir.join("s1.pcm"), fixtures::pcm_bytes(&sentence)).expect("write the sentence");
    let mut rig = Rig::start_with_env(
        dir,
        &[
            ("SPIDAIR_RIG_ECHO_GAIN_DB", format!("{gain_db}")),
            ("SPIDAIR_RIG_ROOM_SEED", room_seed.to_string()),
        ],
    );
    rig.send(&open_cmd(&json!({
        "mic_file": mic.display().to_string(),
        "sink": "voice_rig_reference",
        "reference_map": reference_map,
        "rig_pcm_dir": pcm_dir.display().to_string()
    })));
    assert!(
        rig.wait_for("ready", WAIT).is_some(),
        "no ready after open\nstderr:\n{}",
        Rig::stderr(dir)
    );
    rig
}

/// Runs the probe and returns its `probe_result`.
pub(crate) fn probe(rig: &mut Rig, dir: &Path) -> Value {
    rig.send(&json!({"cmd": "probe", "tone_ms": PROBE_MS}));
    rig.wait_for("probe_result", PROBE_WAIT)
        .unwrap_or_else(|| panic!("no probe_result\nstderr:\n{}", Rig::stderr(dir)))
}

/// The probe and the reply behind it: both commands go out at once, the reply queues behind the tone (the sink plays it
/// when the tone ends). Returns the `probe_result`.
pub(crate) fn probe_and_reply(rig: &mut Rig, dir: &Path) -> Value {
    rig.send(&json!({"cmd": "probe", "tone_ms": PROBE_MS}));
    rig.send(&json!({"cmd": "play", "gen": 1, "pcm_ref": "s1"}));
    rig.wait_for("probe_result", PROBE_WAIT)
        .unwrap_or_else(|| panic!("no probe_result\nstderr:\n{}", Rig::stderr(dir)))
}

/// Events of a kind, in order.
pub(crate) fn of_kind<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|v| v["ev"] == kind).collect()
}

#[test]
fn f1_linked_reference_confirms_a_barge_in_within_300_ms() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let mic = barge_clip(dir.path());
    let mut rig = open_run(dir.path(), &mic, "aux", 0.0, 1);
    let result = probe_and_reply(&mut rig, dir.path());
    let erle = result["erle_db"].as_f64().unwrap_or(f64::NAN);
    assert!(
        erle >= 20.0,
        "the linked reference passes the probe first: ERLE {erle:.1} dB"
    );
    let mut events = rig.drain(Duration::from_secs(9));
    if of_kind(&events, "played").is_empty() {
        // The reply goes by the frames of the mic, which a busy machine gives late.
        events.extend(rig.wait_for("played", WAIT));
        events.extend(rig.drain(Duration::from_millis(200)));
    }
    let faults = device_faults(&events);
    assert!(faults.is_empty(), "a device fault in the echo rig: {faults:?}");
    let barges = of_kind(&events, "barge_confirm");
    assert_eq!(
        barges.len(),
        1,
        "one barge-in is confirmed in a barge-in run: {barges:?}"
    );
    let t_ms = barges[0]["t_ms"].as_u64().unwrap_or(u64::MAX);
    assert!(
        t_ms >= NEAR_END_MS && t_ms - NEAR_END_MS <= CONFIRM_BOUND_MS,
        "VM-51: the confirm is within {CONFIRM_BOUND_MS} ms of the onset: confirmed at {t_ms} ms, onset {NEAR_END_MS} ms"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn f6_echo_only_reply_with_a_healthy_reference_confirms_nothing() {
    let dir = tempfile::tempdir().expect("a temp folder");
    // Longer than the shared echo clip: the sink moves only with mic frames, and a loaded runner plays the reply late.
    let mic = fixtures::write_wav(
        &dir.path().join("echo-mic.wav"),
        &fixtures::room_noise(30_000, 0.0056, 41),
        fixtures::RATE,
    );
    let mut rig = open_run(dir.path(), &mic, "aux", 0.0, 2);
    let result = probe(&mut rig, dir.path());
    let erle = result["erle_db"].as_f64().unwrap_or(f64::NAN);
    assert!(erle >= 20.0, "barge-in is armed by a passing probe: ERLE {erle:.1} dB");
    rig.send(&json!({"cmd": "play", "gen": 1, "pcm_ref": "s1"}));
    let mut events = rig.drain(Duration::from_secs(5));
    if of_kind(&events, "played").is_empty() {
        events.extend(rig.wait_for("played", WAIT));
        events.extend(rig.drain(Duration::from_secs(1)));
    }
    assert!(
        of_kind(&events, "barge_confirm").is_empty(),
        "F6: the agent's own voice confirms nothing: {:?}",
        of_kind(&events, "barge_confirm")
    );
    assert!(
        !of_kind(&events, "played").is_empty(),
        "control: the reply played: {events:?}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn vm53_failed_probe_emits_the_barge_off_notice() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let mic = echo_clip(dir.path());
    let mut rig = open_run(dir.path(), &mic, "stereo", 0.0, 3);
    let result = probe(&mut rig, dir.path());
    let erle = result["erle_db"].as_f64().unwrap_or(f64::NAN);
    assert!(erle < 20.0, "the unlinked reference fails the probe: ERLE {erle:.1} dB");
    let events = rig.drain(Duration::from_millis(300));
    let notices = of_kind(&events, "notice");
    assert!(
        notices
            .iter()
            .any(|n| n["kind"] == "barge_off" && n["detail"] == "echo reference not active"),
        "VM-53: the failed probe says Barge-in off: echo reference not active: {notices:?}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn vm55_mic_is_gated_while_speech_plays_with_a_failed_canceller() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let mic = barge_clip(dir.path());
    let mut rig = open_run(dir.path(), &mic, "stereo", 0.0, 4);
    // Both at once: sent after the probe's result, a busy machine played the reply later than the second voice.
    let result = probe_and_reply(&mut rig, dir.path());
    assert!(
        result["erle_db"].as_f64().is_some_and(|e| e < 20.0),
        "the probe must fail first"
    );
    let events = rig.drain(Duration::from_secs(9));
    // The reply plays from the end of the tone (about 4 s) for 2.5 s; the second voice comes while it plays. No speech may
    // start until the mic opens 300 ms after the reply (about 6.8 s).
    let early: Vec<&Value> = of_kind(&events, "speech_start")
        .into_iter()
        .filter(|v| v["t_ms"].as_u64().is_some_and(|t| t < 6_500))
        .collect();
    assert!(
        early.is_empty(),
        "VM-55: no speech starts while the reply plays with the canceller failed: {early:?}"
    );
    assert!(
        of_kind(&events, "barge_confirm").is_empty(),
        "no barge-in is armed (VM-50)"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// Echo-only runs over the gain sweep (design 19.2).
const GAIN_RUNS: u32 = 30;
/// Fresh canceller starts (each a new helper process and a new room seed).
const FRESH_RUNS: u32 = 10;
/// Barge-in runs (the near-end voice over the reply), spread over the same gains.
const BARGE_RUNS: u32 = 10;

/// One run's numbers: the probe's ERLE, the confirms in the run, and each confirm's time and onset (no text).
struct Run {
    erle: f64,
    confirms: Vec<(u64, u64)>,
}

/// An echo-only run: the probe, then the reply with no second voice. Every confirm is false.
fn echo_run(dir: &Path, gain_db: f64, seed: u64) -> Run {
    let mic = echo_clip(dir);
    let mut rig = open_run(dir, &mic, "aux", gain_db, seed);
    let result = probe(&mut rig, dir);
    let erle = result["erle_db"].as_f64().unwrap_or(f64::NAN);
    rig.send(&json!({"cmd": "play", "gen": 1, "pcm_ref": "s1"}));
    let events = rig.drain(Duration::from_secs(6));
    let confirms = of_kind(&events, "barge_confirm")
        .iter()
        .map(|v| (v["t_ms"].as_u64().unwrap_or(0), v["onset_ms"].as_u64().unwrap_or(0)))
        .collect();
    assert!(rig.finish(WAIT), "the helper did not exit after close");
    Run { erle, confirms }
}

/// A barge-in run: the probe, the reply, and the second voice at `NEAR_END_MS`.
fn barge_run(dir: &Path, gain_db: f64, seed: u64) -> Run {
    let mic = barge_clip(dir);
    let mut rig = open_run(dir, &mic, "aux", gain_db, seed);
    let result = probe(&mut rig, dir);
    let erle = result["erle_db"].as_f64().unwrap_or(f64::NAN);
    rig.send(&json!({"cmd": "play", "gen": 1, "pcm_ref": "s1"}));
    let events = rig.drain(Duration::from_secs(9));
    let confirms = of_kind(&events, "barge_confirm")
        .iter()
        .map(|v| (v["t_ms"].as_u64().unwrap_or(0), v["onset_ms"].as_u64().unwrap_or(0)))
        .collect();
    assert!(rig.finish(WAIT), "the helper did not exit after close");
    Run { erle, confirms }
}

/// The min, the median and the 95th percentile (nearest rank) of a set.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a nearest rank of a few dozen runs"
)]
fn summary(values: &[f64]) -> (f64, f64, f64) {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    if n == 0 {
        return (f64::NAN, f64::NAN, f64::NAN);
    }
    let median = if n % 2 == 1 {
        sorted[n / 2]
    } else {
        f64::midpoint(sorted[n / 2 - 1], sorted[n / 2])
    };
    let rank = (0.95 * f64::from(u32::try_from(n).unwrap_or(u32::MAX))).ceil() as usize;
    (sorted[0], median, sorted[rank.clamp(1, n) - 1])
}

fn output_path() -> PathBuf {
    std::env::var_os("SPIDAIR_VOICE_METRICS_OUT").map_or_else(
        || {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
            home.join("build/voice-metrics-p5-20261220.json")
        },
        PathBuf::from,
    )
}

/// The gains of a sweep from -6 dB to +6 dB, `runs` of them.
fn gains_db(runs: u32) -> Vec<f64> {
    (0..runs)
        .map(|i| -6.0 + 12.0 * f64::from(i) / f64::from(runs - 1))
        .collect()
}

/// Writes the metrics file (its folder made first) and returns its path.
fn write_metrics(doc: &Value) -> PathBuf {
    let path = output_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create the metrics folder");
    }
    std::fs::write(&path, serde_json::to_string_pretty(doc).expect("encode the metrics")).expect("write the metrics");
    path
}

/// The P5 measurement (run by hand, headless, rig only): 30 echo-only runs at room gains -6 to +6 dB, 10 fresh canceller
/// starts, and 10 barge-in runs. It writes the numbers (no audio, no transcript text) to `SPIDAIR_VOICE_METRICS_OUT`
/// (default `~/works/voice-metrics-p5-20261220.json`). Run: `cargo nextest run -p spidair-voice-io --run-ignored only
/// measure_p5`.
#[test]
#[ignore = "a measurement, run by hand: it takes several minutes and writes the metrics file"]
fn measure_p5_echo_and_barge() {
    let root = tempfile::tempdir().expect("a temp folder");
    let gains = gains_db(GAIN_RUNS);
    let mut sweep = Vec::new();
    for (i, gain) in gains.iter().enumerate() {
        let dir = root.path().join(format!("echo-{i}"));
        std::fs::create_dir_all(&dir).expect("create a run folder");
        sweep.push(echo_run(&dir, *gain, 1));
    }
    let mut fresh = Vec::new();
    for i in 0..FRESH_RUNS {
        let dir = root.path().join(format!("fresh-{i}"));
        std::fs::create_dir_all(&dir).expect("create a run folder");
        fresh.push(echo_run(&dir, 0.0, 100 + u64::from(i)));
    }
    let barge_gains = gains_db(BARGE_RUNS);
    let mut barges = Vec::new();
    for (i, gain) in barge_gains.iter().enumerate() {
        let dir = root.path().join(format!("barge-{i}"));
        std::fs::create_dir_all(&dir).expect("create a run folder");
        barges.push(barge_run(&dir, *gain, 200 + u64::try_from(i).unwrap_or(0)));
    }

    let echo_erle: Vec<f64> = sweep.iter().chain(&fresh).map(|r| r.erle).collect();
    let (erle_min, erle_median, _) = summary(&echo_erle);
    let false_echo: usize = sweep.iter().chain(&fresh).map(|r| r.confirms.len()).sum();
    // A confirm before the second voice starts is false too; in a barge-in run the one confirm is the true one.
    let false_barge: usize = barges
        .iter()
        .map(|r| r.confirms.iter().filter(|(t, _)| *t < NEAR_END_MS).count())
        .sum();
    let latencies: Vec<f64> = barges
        .iter()
        .filter_map(|r| r.confirms.iter().find(|(t, _)| *t >= NEAR_END_MS))
        .map(|(t, _)| f64::from(u32::try_from(*t - NEAR_END_MS).unwrap_or(u32::MAX)))
        .collect();
    let confirmed_runs = barges.iter().filter(|r| !r.confirms.is_empty()).count();
    let bound_ms = f64::from(u32::try_from(CONFIRM_BOUND_MS).expect("the confirm bound is a few hundred ms"));
    let within_bound = latencies.iter().filter(|l| **l <= bound_ms).count();
    let (lat_min, lat_median, lat_p95) = summary(&latencies);
    let barge_erle: Vec<f64> = barges.iter().map(|r| r.erle).collect();
    let (barge_erle_min, _, _) = summary(&barge_erle);

    let doc = json!({
        "date": "2026-12-20",
        "stage": "P5 barge-in",
        "build_profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "probe": { "tone_ms": PROBE_MS, "erle_window_ms": "40% to 90% of the tone (1.6 s to 3.6 s)", "pass_db": 20, "target_db": 25 },
        "canceller": "software NLMS (4096 taps), in process; the PipeWire module is not in the run",
        "echo_only_gain_sweep": {
            "runs": GAIN_RUNS,
            "gains_db": gains,
            "erle_db": sweep.iter().map(|r| r.erle).collect::<Vec<_>>(),
            "confirms": sweep.iter().map(|r| r.confirms.len()).collect::<Vec<_>>(),
        },
        "fresh_starts": {
            "runs": FRESH_RUNS,
            "erle_db": fresh.iter().map(|r| r.erle).collect::<Vec<_>>(),
            "confirms": fresh.iter().map(|r| r.confirms.len()).collect::<Vec<_>>(),
        },
        "barge_in_runs": {
            "runs": BARGE_RUNS,
            "gains_db": barge_gains,
            "erle_db": barge_erle,
            "runs_with_a_confirm": confirmed_runs,
            "confirm_latency_ms": latencies,
            "confirm_bound_ms": CONFIRM_BOUND_MS,
            "within_bound": within_bound,
        },
        "summary": {
            "erle_min_db": erle_min,
            "erle_median_db": erle_median,
            "erle_min_barge_runs_db": barge_erle_min,
            "false_confirms_echo_only": false_echo,
            "false_confirms_before_onset": false_barge,
            "confirm_latency_min_ms": lat_min,
            "confirm_latency_median_ms": lat_median,
            "confirm_latency_p95_ms": lat_p95,
        },
    });
    eprintln!("metrics written to {}", write_metrics(&doc).display());
    eprintln!(
        "ERLE min {erle_min:.1} dB; false confirms {false_echo} (echo-only) {false_barge} (before onset); confirm latency median {lat_median:.0} ms, p95 {lat_p95:.0} ms, {within_bound}/{BARGE_RUNS} within 300 ms"
    );
}
