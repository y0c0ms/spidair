//! Review finding 9: the pro-audio AUX map. The spike's report (`~/works/voice-spike/REPORT.md`, section 12, "Resolution")
//! says the reference sink in the FL/FR mapping was silent (no channel link, nothing plays), and that the working reference
//! is on the AUX positions (AUX0 and AUX1, `audio.position`). The helper's default reference map (`open` with no
//! `reference_map`) is the AUX map, and `stereo` is the FL/FR map: the echo passes the probe on AUX and fails it on FL/FR.

use super::{Rig, WAIT, fixtures, open_cmd};
use serde_json::json;
use std::path::Path;
use std::time::Duration;

/// The ERLE of a probe run with `reference_map` (None: the field left out of `open`, so the default applies).
fn erle_with_map(dir: &Path, reference_map: Option<&str>) -> (f64, serde_json::Value) {
    let mic = fixtures::write_wav(
        &dir.join("near-end.wav"),
        &fixtures::room_noise(6000, 0.0056, 91),
        fixtures::RATE,
    );
    let mut rig = Rig::start(dir);
    let mut open = json!({"mic_file": mic.display().to_string(), "sink": "voice_rig_reference"});
    if let Some(map) = reference_map {
        open["reference_map"] = json!(map);
    }
    rig.send(&open_cmd(&open));
    assert!(rig.wait_for("ready", WAIT).is_some(), "no ready\n{}", Rig::stderr(dir));
    rig.send(&json!({"cmd": "probe", "tone_ms": 1500}));
    let result = rig
        .wait_for("probe_result", Duration::from_secs(30))
        .unwrap_or_else(|| panic!("no probe_result\n{}", Rig::stderr(dir)));
    assert!(rig.finish(WAIT), "the helper did not exit after close");
    (result["erle_db"].as_f64().unwrap_or(f64::NAN), result)
}

#[test]
fn spike_s12_aux_is_the_default_map_and_fl_fr_stays_silent() {
    let aux_dir = tempfile::tempdir().expect("a temp folder");
    let (aux_erle, aux) = erle_with_map(aux_dir.path(), None);
    assert!(
        aux_erle >= 20.0,
        "the default reference map is the AUX map (spike section 12): ERLE {aux_erle:.1} dB must pass at 20 dB or more"
    );
    assert_eq!(
        aux["reference_state"],
        json!("running"),
        "the AUX reference sink runs (section 12)"
    );

    let fl_dir = tempfile::tempdir().expect("a temp folder");
    let (fl_erle, _) = erle_with_map(fl_dir.path(), Some("stereo"));
    assert!(
        fl_erle < 20.0,
        "the FL/FR reference is the silent one (spike section 12): ERLE {fl_erle:.1} dB must fail the probe"
    );
}
