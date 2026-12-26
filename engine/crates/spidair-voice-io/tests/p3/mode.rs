//! VM-07, VM-154, VM-180 and F9: the listening mode follows the canceller; push to talk is the fallback, and Windows
//! uses push to talk until a probe passes on that machine.

use spidair_voice_io::mode::{Mode, Platform, select};

#[test]
fn vm07_linux_with_a_healthy_canceller_offers_open_mic_with_barge_in() {
    let offer = select(Platform::Linux, "ok", false);
    assert_eq!(
        offer.mode,
        Mode::OpenMic,
        "VM-07: open mic is the default with a canceller that is ok"
    );
    assert!(offer.open_mic_offered && offer.barge_in_offered);
}

#[test]
fn vm154_missing_canceller_is_push_to_talk_only() {
    let offer = select(Platform::Linux, "missing", false);
    assert_eq!(offer.mode, Mode::PushToTalk, "VM-154: no canceller, push to talk");
    assert!(!offer.open_mic_offered, "VM-154: open mic is not offered");
    assert!(!offer.barge_in_offered, "VM-154: barge-in is not offered");
    assert_eq!(
        offer.notice.as_deref(),
        Some("Push to talk: echo canceller not available"),
        "VM-154: the strip says why"
    );
}

#[test]
fn f9_failed_canceller_is_push_to_talk_only() {
    let offer = select(Platform::Linux, "failed", false);
    assert_eq!(offer.mode, Mode::PushToTalk, "F9: a failed probe is push to talk");
    assert!(
        !offer.open_mic_offered && !offer.barge_in_offered,
        "F9: no open mic, no barge-in"
    );
}

#[test]
fn vm180_windows_is_push_to_talk_regardless_of_the_canceller_until_a_probe_passes() {
    // The Windows flag is fake here: the canceller reads ok, but no probe has passed on this machine.
    let offer = select(Platform::Windows, "ok", false);
    assert_eq!(
        offer.mode,
        Mode::PushToTalk,
        "VM-180: push to talk until the ERLE probe passes"
    );
    assert!(
        !offer.open_mic_offered && !offer.barge_in_offered,
        "VM-180: no open mic, no barge-in"
    );
}

#[test]
fn vm180_windows_offers_open_mic_once_a_probe_has_passed_on_this_machine() {
    let offer = select(Platform::Windows, "ok", true);
    assert_eq!(
        offer.mode,
        Mode::OpenMic,
        "VM-180: after a passing probe the default applies"
    );
}
