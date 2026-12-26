//! P3 headless measurements (the change record's MEASURE section). Both tests are `#[ignore]`d: they take real time (a
//! 60 s listening run) and write numbers only, to `~/works/voice-metrics-p3-20261220.json`, merged with the numbers the
//! other P3 measurement wrote there. Run with `cargo nextest run --run-ignored only -E 'test(p3_measure)'`.

use super::fixtures::{RATE, concat, samples_for, write_wav};
use super::{Rig, hold_ptt, open_cmd};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The metrics file of the P3 change record (numbers only, no transcript).
fn metrics_path() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("build/voice-metrics-p3-20261220.json")
}

/// Merges `fields` into the metrics file (created when absent).
fn merge_metrics(fields: &Value) {
    let path = metrics_path();
    let mut record: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({}));
    if let (Some(base), Some(more)) = (record.as_object_mut(), fields.as_object()) {
        for (key, value) in more {
            base.insert(key.clone(), value.clone());
        }
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, record.to_string());
}

/// The endpointing decision time on the synthetic fixture: the `speech_end` decision against the end of the voice.
#[test]
#[ignore = "measurement: real-time clip, writes ~/works/voice-metrics-p3-20261220.json"]
fn p3_measure_endpointing_decision_time() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    // Quiet 500 ms, 1200 ms of vowel train (voice ends at 1700 ms), then 2000 ms of silence.
    let clip = concat(&[
        vec![0; samples_for(RATE, 500)],
        super::fixtures::speech_like(1200, 41),
        vec![0; samples_for(RATE, 2000)],
    ]);
    let path = write_wav(&dir.path().join("decision.wav"), &clip, RATE);
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({ "mic_file": path.display().to_string() })));
    hold_ptt(&mut rig);
    let end = rig.wait_for("speech_end", Duration::from_secs(10));
    let Some(end) = end else {
        panic!("no speech_end on the synthetic fixture");
    };
    let decided = end["t_ms"].as_u64().unwrap_or(0);
    // The voice ends at 1700 ms in the clip; the window is 1000 ms (design 5.1). The decision lands on a frame end.
    let after_voice = decided.saturating_sub(1700);
    assert!(
        (1000..=1100).contains(&after_voice),
        "decision {after_voice} ms after the voice (window 1000 ms)"
    );
    merge_metrics(&json!({
        "endpoint_decision_ms_after_voice_end": after_voice,
        "endpoint_decision_t_ms": decided,
        "endpoint_window_ms": 1000,
        "endpoint_fixture": "synthetic vowel train, voice 500 to 1700 ms, silence after",
    }));
}

/// The helper's CPU share while listening for 60 s: user and system time of the helper process over the wall time.
#[test]
#[ignore = "measurement: a 60 s listening run, writes ~/works/voice-metrics-p3-20261220.json"]
fn p3_measure_listening_cpu_share_60s() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    // 60 s of listening: speech in short phrases through a quiet room, so the detector and the front end both run.
    let mut parts = Vec::new();
    for phrase in 0..6u64 {
        parts.push(vec![0; samples_for(RATE, 1500)]);
        parts.push(super::fixtures::speech_like(1200, 50 + phrase));
    }
    parts.push(vec![0; samples_for(RATE, 60_000 - 6 * 2700)]);
    let clip = concat(&parts);
    let path = write_wav(&dir.path().join("listen.wav"), &clip, RATE);
    let mut rig = Rig::start(dir.path());
    let ticks_per_s = clock_ticks();
    rig.send(&open_cmd(&json!({ "mic_file": path.display().to_string() })));
    hold_ptt(&mut rig);
    let started = Instant::now();
    let cpu_before = cpu_ticks(rig.pid());
    let _ = rig.drain(Duration::from_secs(60));
    let wall = started.elapsed().as_secs_f64();
    let ticks = cpu_ticks(rig.pid()).saturating_sub(cpu_before);
    let cpu = f64::from(u32::try_from(ticks).unwrap_or(u32::MAX)) / ticks_per_s;
    let share = cpu / wall;
    merge_metrics(&json!({
        "helper_cpu_share_listening_60s": (share * 1000.0).round() / 1000.0,
        "helper_cpu_seconds_60s": (cpu * 1000.0).round() / 1000.0,
        "helper_wall_seconds": (wall * 10.0).round() / 10.0,
        "helper_cpu_run": "rig, no speech service, 6 phrases in 60 s",
    }));
    assert!(
        share <= 0.10,
        "the helper uses {:.1}% of one core while listening (target 10%)",
        share * 100.0
    );
}

/// Clock ticks per second of `/proc` (the `CLK_TCK` of the system; 100 when `getconf` is missing).
fn clock_ticks() -> f64 {
    std::process::Command::new("getconf")
        .arg("CLK_TCK")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .unwrap_or(100.0)
}

/// The user and system ticks of a process (`/proc/<pid>/stat` fields 14 and 15); 0 when unreadable.
fn cpu_ticks(pid: u32) -> u64 {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return 0;
    };
    // The command name is in parentheses and may hold spaces: the fields after its last ')' start at field 3.
    let Some(rest) = stat.rsplit_once(')').map(|(_, rest)| rest) else {
        return 0;
    };
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let user = fields.get(11).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let system = fields.get(12).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    user + system
}
