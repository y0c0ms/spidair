//! The speech service fails for a while (F13): the recording it refused is sent to it again, and voice goes on when it
//! answers.

use super::p3::{Fake, Reply, Seen, clip, count_ev, finals, has_error, pump, quiet, voice};
use super::{Rig, WAIT, open_cmd};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// One error 500 lost the utterance, and nothing was heard until voice was turned off and on.
#[test]
fn an_utterance_refused_once_still_arrives_and_the_next_one_is_heard() {
    let refuse = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&refuse);
    let stt = Fake::start(Arc::new(move |_: &Seen, index: usize| Reply {
        status: if flag.load(Ordering::SeqCst) { 500 } else { 200 },
        text: format!("request {index}"),
        delay: Duration::ZERO,
    }));
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    // The first utterance is too short for a partial, so its only request is the final.
    let mic = clip(
        dir.path(),
        "two.wav",
        &[quiet(1500), voice(1200, 31), quiet(5000), voice(1200, 32), quiet(1500)],
    );
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({ "mic_file": mic, "stt_url": stt.url })));
    let started = pump(&mut rig, Duration::from_secs(20), |e| count_ev(e, "speech_start") > 0);
    assert_eq!(count_ev(&started, "speech_start"), 1);
    refuse.store(true, Ordering::SeqCst);
    let down = pump(&mut rig, Duration::from_secs(8), |e| has_error(e, "stt_down"));
    assert!(has_error(&down, "stt_down"), "the user is told");
    let refused = stt.requests().last().map(|r| r.body.clone());
    refuse.store(false, Ordering::SeqCst);
    let back = pump(&mut rig, Duration::from_secs(20), |e| finals(e).len() == 2);
    assert_eq!(finals(&back).len(), 2, "both utterances arrive: {back:?}");
    assert!(
        back.iter().any(|(_, v)| v["ev"] == "notice" && v["kind"] == "stt_up"),
        "and that it works again is said"
    );
    let sent = stt
        .requests()
        .iter()
        .filter(|r| Some(&r.body) == refused.as_ref())
        .count();
    assert_eq!(sent, 2, "the same recording, once more");
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}
