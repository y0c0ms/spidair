//! Hold to speak through the helper binary: a recorded clip or a stand-in for `parec` as the mic, and a fake speech service.
//! No device is opened.

use super::p3::{Fake, Stamped, clip, count_ev, finals, fixed, pump, quiet, voice};
use super::{Rig, WAIT, open_cmd};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn open(clip: &str, stt_url: &str) -> Value {
    open_cmd(&json!({"mode": "dictation", "mic_file": clip, "stt_url": stt_url}))
}

/// The next event `ev` of the dictation.
fn next(rig: &mut Rig, ev: &str, within: Duration) -> Option<Value> {
    let end = Instant::now() + within;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        let event = rig.wait_for("dictation", left)?["event"].take();
        if event["ev"] == ev {
            return Some(event);
        }
    }
    None
}

/// The events `ev` of the dictation among `events`.
fn dictated(events: &[Stamped], ev: &str) -> Vec<Value> {
    events
        .iter()
        .filter(|(_, e)| e["ev"] == "dictation" && e["event"]["ev"] == ev)
        .map(|(_, e)| e["event"].clone())
        .collect()
}

/// Records until `ms` of the clip were heard.
fn record(rig: &mut Rig, ms: u64) {
    while next(rig, "level", WAIT).expect("a level")["ms"].as_u64() < Some(ms) {}
}

fn let_go(rig: &mut Rig) {
    rig.send(&json!({"cmd": "dictate", "down": false}));
}

#[test]
fn what_was_said_until_the_key_went_up_is_one_text_with_its_pauses() {
    let stt = Fake::start(fixed("Check the pods. Then the nodes."));
    let dir = tempfile::tempdir().expect("a temp folder");
    // The pause is longer than the silence that ends an utterance in voice mode.
    let mic = clip(
        dir.path(),
        "said.wav",
        &[quiet(300), voice(900, 1), quiet(1500), voice(900, 2)],
    );
    let mut rig = Rig::start(dir.path());
    rig.send(&open(&mic, &stt.url));
    record(&mut rig, 3400);
    let live = next(&mut rig, "transcript", WAIT).expect("the live words");
    assert_eq!(live["kind"], "partial");
    let_go(&mut rig);
    let text = loop {
        let event = next(&mut rig, "transcript", WAIT).expect("the text");
        if event["kind"] == "final" {
            break event;
        }
    };
    assert_eq!(text["text"], "Check the pods. Then the nodes.");
    let _ = pump(&mut rig, Duration::from_millis(300), |_| false);
    let after = pump(&mut rig, Duration::from_millis(500), |_| false);
    assert!(after.is_empty(), "the mic is closed: {after:?}");
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn nothing_said_is_not_sent() {
    let stt = Fake::start(fixed("Thank you."));
    let dir = tempfile::tempdir().expect("a temp folder");
    let mic = clip(dir.path(), "off.wav", &[vec![0; 16_000]]);
    let mut rig = Rig::start(dir.path());
    for early in [
        json!({"cmd": "mute", "on": true}),
        json!({"cmd": "dictate", "down": true}),
    ] {
        rig.send(&early);
        assert_eq!(
            rig.wait_for("error", WAIT).expect("an error")["kind"],
            "not_open",
            "{early}"
        );
    }
    rig.send(&open(&mic, &stt.url));
    rig.send(&open(&mic, &stt.url));
    assert_eq!(rig.wait_for("error", WAIT).expect("an error")["kind"], "already_open");
    let hearing = next(&mut rig, "notice", WAIT).expect("a notice");
    assert_eq!(
        (&hearing["kind"], &hearing["detail"]),
        (&json!("hearing"), &json!("no_sound"))
    );
    let_go(&mut rig);
    let nothing = next(&mut rig, "notice", WAIT).expect("the end");
    assert_eq!(
        (&nothing["kind"], &nothing["detail"]),
        (&json!("nothing"), &json!("no_sound"))
    );
    assert_eq!(stt.count(), 0);
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[cfg(unix)]
mod with_a_mic {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    /// A `parec` that sends `seconds` of a loud tone at the pace of a mic, and then does `then`.
    fn parec(dir: &Path, seconds: u32, then: &str) -> Vec<(&'static str, String)> {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).expect("a bin folder");
        let tone: Vec<u8> = (0..1024)
            .flat_map(|i| if i % 16 < 8 { 6000i16 } else { -6000 }.to_le_bytes())
            .collect();
        std::fs::write(dir.join("tone"), tone).expect("the tone");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{0}/args'\necho $$ > '{0}/pid'\nn=0\nwhile [ $n -lt {1} ]; do cat '{0}/tone'; sleep 0.06; n=$((n+1)); done\n{then}\n",
            dir.display(),
            seconds * 16,
        );
        let path = bin.join("parec");
        std::fs::write(&path, script).expect("the stand-in");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("make it runnable");
        vec![("PATH", format!("{}:/usr/bin:/bin", bin.display()))]
    }

    fn live(stt_url: &str) -> Value {
        json!({"cmd": "open", "device_in": null, "device_out": null, "mode": "dictation", "silence_ms": 1000, "stt_url": stt_url})
    }

    #[test]
    fn only_the_microphone_is_opened_and_it_is_closed_when_the_key_goes_up() {
        let stt = Fake::start(fixed("Hello."));
        let dir = tempfile::tempdir().expect("a temp folder");
        let mut rig = Rig::start_with_env(dir.path(), &parec(dir.path(), 60, ""));
        rig.send(&live(&stt.url));
        record(&mut rig, 1000);
        let_go(&mut rig);
        assert_eq!(next(&mut rig, "transcript", WAIT).expect("the text")["kind"], "final");
        let pid = std::fs::read_to_string(dir.path().join("pid")).expect("the mic ran");
        assert!(!Path::new("/proc").join(pid.trim()).exists(), "the mic is closed");
        let args = std::fs::read_to_string(dir.path().join("args")).expect("its arguments");
        assert_eq!(args.lines().count(), 1, "opened once: {args}");
        assert!(rig.finish(WAIT), "the helper did not exit after close");
    }

    #[test]
    fn a_microphone_that_ends_or_hangs_ends_the_recording_with_what_was_said() {
        for then in ["exit 1", "exec sleep 60"] {
            let stt = Fake::start(fixed("Half of it."));
            let dir = tempfile::tempdir().expect("a temp folder");
            let mut rig = Rig::start_with_env(dir.path(), &parec(dir.path(), 1, then));
            rig.send(&live(&stt.url));
            let ended = next(&mut rig, "notice", WAIT).expect("it ends by itself");
            assert_eq!(
                (&ended["kind"], &ended["detail"]),
                (&json!("ended"), &json!("mic")),
                "{then}"
            );
            assert_eq!(
                next(&mut rig, "transcript", WAIT).expect("the text")["text"],
                "Half of it."
            );
            assert!(rig.finish(WAIT), "the helper did not exit after close");
        }
    }

    #[test]
    fn one_thrown_away_closes_the_microphone() {
        let stt = Fake::start(fixed("Hello."));
        let dir = tempfile::tempdir().expect("a temp folder");
        let mut rig = Rig::start_with_env(dir.path(), &parec(dir.path(), 60, ""));
        rig.send(&live(&stt.url));
        record(&mut rig, 500);
        rig.send(&json!({"cmd": "discard"}));
        let pid = std::fs::read_to_string(dir.path().join("pid")).expect("the mic ran");
        let end = Instant::now() + WAIT;
        while Path::new("/proc").join(pid.trim()).exists() {
            assert!(Instant::now() < end, "the mic is still open");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(rig.finish(WAIT), "the helper did not exit after close");
    }

    /// The mic of `voice.inputDevice` while it is there, or while nobody can say; else the system's default.
    #[test]
    fn the_microphone_of_the_settings_is_used_while_it_is_there() {
        for (sources, wanted) in [
            (None, true),
            (Some(""), true),
            (Some("desk"), true),
            (Some("other"), false),
        ] {
            let stt = Fake::start(fixed("Hello."));
            let dir = tempfile::tempdir().expect("a temp folder");
            let env = parec(dir.path(), 60, "");
            // `pactl` as the sound server answers it: no sinks, and these sources. Without a server it fails.
            let list = match sources {
                None => "exit 1".to_owned(),
                Some(name) => format!(
                    r#"case "$*" in *sinks*) echo '[]' ;; *short*) [ -z "{name}" ] || printf '1\t{name}\n' ;; esac"#
                ),
            };
            let pactl = dir.path().join("bin/pactl");
            std::fs::write(&pactl, format!("#!/bin/sh\n{list}\n")).expect("the stand-in");
            std::fs::set_permissions(&pactl, std::fs::Permissions::from_mode(0o755)).expect("make it runnable");
            let mut rig = Rig::start_with_env(dir.path(), &env);
            let mut open = live(&stt.url);
            open["device_in"] = json!("desk");
            rig.send(&open);
            record(&mut rig, 100);
            let args = std::fs::read_to_string(dir.path().join("args")).expect("its arguments");
            assert_eq!(args.contains("--device=desk"), wanted, "{sources:?}: {args}");
            assert!(rig.finish(WAIT), "the helper did not exit after close");
        }
    }

    #[test]
    fn no_microphone_and_no_speech_server_are_said_at_once() {
        let stt = Fake::start(fixed("Hello."));
        let dir = tempfile::tempdir().expect("a temp folder");
        let mut rig = Rig::start(dir.path());
        rig.send(&live(&stt.url));
        assert_eq!(next(&mut rig, "error", WAIT).expect("an error")["kind"], "no_input");
        assert!(rig.finish(WAIT), "the helper did not exit after close");

        let mut rig = Rig::start_with_env(dir.path(), &parec(dir.path(), 60, ""));
        rig.send(&live("http://127.0.0.1:1"));
        assert_eq!(next(&mut rig, "error", WAIT).expect("an error")["kind"], "stt_down");
        assert!(rig.finish(WAIT), "the helper did not exit after close");
    }
}

/// With voice on, hold to speak records on the session's mic: the conversation hears nothing of it, muted or not, and goes
/// on afterwards.
#[test]
fn with_voice_on_the_words_are_the_dictations_and_the_conversation_hears_none_of_them() {
    let stt = Fake::start(fixed("the words"));
    let dir = tempfile::tempdir().expect("a temp folder");
    let mic = clip(
        dir.path(),
        "talk.wav",
        &[quiet(300), voice(1200, 3), quiet(2500), voice(40_000, 4)],
    );
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(
        &json!({"mic_file": mic, "stt_url": stt.url, "mode": "open_mic", "silence_ms": 600}),
    ));
    rig.send(&json!({"cmd": "dictate", "down": true}));
    // By the recording's own clock: a busy machine is slower than the wall's.
    let held = pump(&mut rig, WAIT, |e| {
        dictated(e, "level").last().and_then(|l| l["ms"].as_u64()) >= Some(4300)
    });
    assert_eq!(count_ev(&held, "speech_start"), 0, "{held:?}");
    assert!(dictated(&held, "level").len() > 20, "{held:?}");
    let_go(&mut rig);
    let after = pump(&mut rig, WAIT, |e| {
        dictated(e, "transcript").iter().any(|t| t["kind"] == "final")
    });
    assert_eq!(finals(&after).len(), 0, "nothing is said to the agent: {after:?}");
    let said = dictated(&after, "transcript");
    assert_eq!(
        said.last().map(|t| t["text"].clone()),
        Some(json!("the words")),
        "{after:?}"
    );

    // The open mic listens again, and one thrown away says nothing.
    let mut on = after;
    on.extend(pump(&mut rig, WAIT, |e| count_ev(e, "speech_start") > 0));
    assert_eq!(count_ev(&on, "speech_start"), 1, "{on:?}");
    rig.send(&json!({"cmd": "mute", "on": true}));
    rig.send(&json!({"cmd": "dictate", "down": true}));
    let again = pump(&mut rig, WAIT, |e| !dictated(e, "level").is_empty());
    assert!(!dictated(&again, "level").is_empty(), "over a mute: {again:?}");
    rig.send(&json!({"cmd": "discard"}));
    // A level that was on its way may still come; a mic that opened again would be heard at once.
    let on_its_way = pump(&mut rig, Duration::from_millis(300), |_| false);
    assert_eq!(
        count_ev(&on_its_way, "speech_start"),
        0,
        "muted as before: {on_its_way:?}"
    );
    let thrown = pump(&mut rig, Duration::from_secs(2), |_| false);
    assert_eq!(
        count_ev(&thrown, "dictation") + count_ev(&thrown, "speech_start"),
        0,
        "{thrown:?}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}
