//! VM-151 and F14: device loss falls back to the default device with a `device` event; with no device, voice turns off.
//! The race of a device lost during a partial request is in the same module.

use spidair_voice_io::device::{InFlight, on_device_lost};
use spidair_voice_io::protocol::Event;

#[test]
fn vm151_lost_microphone_falls_back_to_the_default_with_a_device_event() {
    let report = on_device_lost("usb-mic", &["default".to_owned()], InFlight::Nothing);
    assert_eq!(
        report.capturing_on.as_deref(),
        Some("default"),
        "VM-151: the default microphone is used"
    );
    assert!(!report.voice_off, "VM-151: voice stays on when a device is left");
    assert!(
        report.events.contains(&Event::Device {
            event: "lost".into(),
            name: "usb-mic".into()
        }),
        "VM-151: a device event names the lost device: {:?}",
        report.events
    );
    assert!(
        report.events.contains(&Event::Device {
            event: "fallback".into(),
            name: "default".into()
        }),
        "VM-151: a device event names the fallback: {:?}",
        report.events
    );
}

#[test]
fn vm151_no_device_at_all_turns_voice_off() {
    let report = on_device_lost("usb-mic", &[], InFlight::Nothing);
    assert!(report.voice_off, "VM-151: with no device voice turns off");
    assert_eq!(report.capturing_on, None, "VM-151: nothing is captured");
}

#[test]
fn f14_device_lost_mid_utterance_keeps_the_utterance_and_falls_back() {
    let report = on_device_lost("usb-mic", &["default".to_owned()], InFlight::Utterance);
    assert!(
        report.utterance_kept,
        "F14: the open utterance is closed and kept, not dropped"
    );
    assert_eq!(
        report.capturing_on.as_deref(),
        Some("default"),
        "F14: capture continues on the default"
    );
}

#[test]
fn race_device_lost_during_a_partial_request_discards_the_partial() {
    let report = on_device_lost("usb-mic", &["default".to_owned()], InFlight::PartialRequest);
    assert!(
        report.partial_discarded,
        "a partial of the lost device is discarded, not shown as final"
    );
    assert_eq!(
        report.capturing_on.as_deref(),
        Some("default"),
        "capture continues on the default"
    );
}
