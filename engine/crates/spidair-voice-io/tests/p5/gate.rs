//! VM-55: the half-duplex gate while speech plays. With the canceller not healthy, the mic is not forwarded while speech
//! plays, and it opens 300 ms after playback ends; with the canceller healthy the gate does not close.

use spidair_voice_io::gate::{HalfDuplex, REOPEN_MS};

#[test]
fn vm55_mic_gated_while_speech_plays_and_open_300_ms_after() {
    let mut gate = HalfDuplex::new();
    gate.frame(0, false);
    gate.frame(32, true);
    assert!(
        gate.closed(32, false),
        "speech plays with the canceller failed: the mic is gated"
    );
    assert!(gate.closed(500, false), "still playing: still gated");
    gate.frame(640, false);
    assert_eq!(REOPEN_MS, 300);
    assert!(
        gate.closed(640 + 299, false),
        "closed until 300 ms after the sentence ends"
    );
    assert!(!gate.closed(640 + 300, false), "open 300 ms after the sentence ends");
}

#[test]
fn vm55_healthy_canceller_is_not_gated() {
    let mut gate = HalfDuplex::new();
    gate.frame(0, true);
    assert!(
        !gate.closed(0, true),
        "with a healthy canceller the user can interrupt by voice (barge-in)"
    );
}
