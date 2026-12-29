//! The reply must not be heard as the user (operator, 27 Dec 2026: on line out, with the setting for headphones on, the
//! reply cut itself off and pieces of it became prompts). The helper runs with the stand-ins of `live_route`, and the
//! room is simulated: what `paplay` gets comes back through `parec` while the speakers are loud, and not through the
//! echo canceller's source. No device is opened. Unix only: the stand-ins are shell scripts.

#![cfg(unix)]

use super::live_route::{Fake, output_notice, speech_service_with, wait};
use super::p3::{quiet, voice};
use super::{Rig, WAIT, open_cmd};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// A reply of 9 seconds.
const LONG: &str = "The new version is installed and it is running now, and the checks of the last build passed as well, so nothing is left to do for you here at the moment.";

/// The operator's card: line out and headphones on one sink, told apart by the active port.
fn card(active: &str) -> String {
    format!(
        r#"{{"name":"analog","description":"Analog","active_port":"{active}","ports":[{{"name":"lineout","type":"Line"}},{{"name":"phones","type":"Headphones"}}],"properties":{{"device.icon_name":"audio-card-analog"}}}}"#
    )
}

/// A voice at 24 kHz that the speech detector takes for one.
fn spoken(_: &str, samples: usize) -> Vec<i16> {
    let ms = u32::try_from(samples / 24).unwrap_or(1000) + 100;
    let said = voice(ms, 77);
    // Three samples for every two.
    (0..samples)
        .map(|i| said.get(i * 2 / 3).copied().unwrap_or_default())
        .collect()
}

/// The room with `sink` as the default; `loud`: the mic hears it.
fn room(sink: &str, name: &str, loud: bool) -> Fake {
    let fake = Fake::new(&[sink], name);
    fake.write("echo", "");
    fake.write("played", "");
    fake.room(&[voice(4000, 51), quiet(4000)]);
    if loud {
        fake.write("loud", "");
    }
    fake
}

/// The helper with the setting for headphones on.
fn open(fake: &Fake) -> Rig {
    let mut rig = fake.helper();
    rig.send(&open_cmd(&json!({
        "tts_url": speech_service_with(spoken),
        "barge_in_without_canceller": true
    })));
    rig
}

fn start_reply(rig: &mut Rig) {
    start(rig, 1);
}

fn start(rig: &mut Rig, generation: u64) {
    rig.send(&json!({"cmd": "speak", "gen": generation, "text": LONG, "voice": "v", "speed": 1.0}));
    wait(rig, "speaking", |v| v["gen"] == json!(generation));
    std::thread::sleep(Duration::from_secs(1));
}

/// Everything until the reply has ended. Its nine seconds are counted in frames of the stand-in mic, which a busy machine
/// gives slowly.
fn to_the_end(rig: &mut Rig) -> Vec<Value> {
    let deadline = Instant::now() + WAIT * 2;
    let mut events = Vec::new();
    while Instant::now() < deadline && !events.iter().any(|v: &Value| v["ev"] == json!("played")) {
        events.extend(rig.drain(Duration::from_millis(200)));
    }
    events
}

fn not_interrupted(events: &[Value]) {
    let of = |kind: &str| events.iter().filter(|v| v["ev"] == json!(kind)).count();
    assert_eq!(of("barge_confirm"), 0, "the reply interrupted itself: {events:?}");
    assert_eq!(of("speech_start"), 0, "the reply was heard as speech: {events:?}");
    assert_eq!(of("played"), 1, "the reply ended: {events:?}");
}

/// The headphones are pulled out while a reply plays: it goes on from the speakers.
#[test]
fn headphones_pulled_out_in_the_middle_of_a_reply_do_not_let_it_interrupt_itself() {
    let fake = room(&card("phones"), "analog", false);
    let mut rig = open(&fake);
    output_notice(&mut rig, "Analog: headphones, echo canceller off");
    start_reply(&mut rig);
    fake.write("loud", "");
    fake.sinks(&[&card("lineout")], "analog");
    fake.changed();
    let events = to_the_end(&mut rig);
    not_interrupted(&events);
    assert!(
        events
            .iter()
            .any(|v| v["detail"] == json!("Analog: speakers, echo canceller on")),
        "{events:?}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// The other way round: with the headphones in, the user interrupts without a canceller.
#[test]
fn headphones_plugged_in_in_the_middle_of_a_reply_let_the_user_interrupt_it() {
    let fake = room(&card("lineout"), "analog", true);
    let mut rig = open(&fake);
    output_notice(&mut rig, "Analog: speakers, echo canceller on");
    start_reply(&mut rig);
    std::fs::remove_file(fake.file("loud")).expect("the speakers were loud");
    fake.sinks(&[&card("phones")], "analog");
    fake.changed();
    output_notice(&mut rig, "Analog: headphones, echo canceller off");
    fake.write("talk", "");
    wait(&mut rig, "barge_confirm", |_| true);
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// Real speech over a reply on speakers, with the canceller on: the 250 ms rule.
#[test]
fn the_user_interrupts_a_reply_on_speakers_through_the_canceller() {
    let fake = room(&card("lineout"), "analog", true);
    let mut rig = open(&fake);
    output_notice(&mut rig, "Analog: speakers, echo canceller on");
    // The canceller learns the room from the first reply, with the mic closed.
    start_reply(&mut rig);
    not_interrupted(&to_the_end(&mut rig));
    start(&mut rig, 2);
    assert!(
        rig.drain(Duration::from_secs(1))
            .iter()
            .all(|v| v["ev"] != json!("barge_confirm")),
        "nobody spoke yet"
    );
    fake.write("talk", "");
    let confirm = wait(&mut rig, "barge_confirm", |_| true);
    let ms = |key: &str| confirm[key].as_u64().unwrap_or_default();
    assert!(ms("t_ms") - ms("onset_ms") <= 288, "{confirm}");
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn speakers_with_no_canceller_to_load_close_the_mic_whatever_the_setting_says() {
    let fake = room(&card("lineout"), "analog", true);
    fake.write("no_ec", "");
    let mut rig = open(&fake);
    output_notice(&mut rig, "Analog: speakers, echo canceller off");
    start_reply(&mut rig);
    not_interrupted(&to_the_end(&mut rig));
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// A sink that does not say what it is may be speakers behind another program (this PC has one): the setting is a guess,
/// the canceller is not.
#[test]
fn an_output_that_does_not_say_what_it_is_gets_the_canceller_with_the_setting_on_too() {
    let fake = room(r#"{"name":"virtual","description":"Virtual"}"#, "virtual", true);
    let mut rig = open(&fake);
    start_reply(&mut rig);
    not_interrupted(&to_the_end(&mut rig));
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// With no `pactl` nothing says what plays: the setting alone does not open the mic.
#[test]
fn without_pactl_the_setting_does_not_open_the_mic_over_a_reply() {
    let fake = room(&card("lineout"), "analog", true);
    fake.write("no_pactl", "");
    let mut rig = open(&fake);
    start_reply(&mut rig);
    not_interrupted(&to_the_end(&mut rig));
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// The host heard the reply back twice on what counts as headphones (an open headset, a wrong port): the mic closes.
#[test]
fn an_echo_on_headphones_ends_the_trust_in_them() {
    let fake = room(&card("phones"), "analog", true);
    let mut rig = open(&fake);
    output_notice(&mut rig, "Analog: headphones, echo canceller off");
    rig.send(&json!({"cmd": "distrust_canceller"}));
    start_reply(&mut rig);
    not_interrupted(&to_the_end(&mut rig));
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}
