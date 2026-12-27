//! Device loss (design 16b F14, VM-151): a lost capture device falls back to the default device with a `device` event;
//! with no device at all, voice turns off.
//!
//! The policy is the function `on_device_lost`: it names the fallback and the events; the capture backend does the switch.

use crate::protocol::Event;

/// What the capture was doing when its device was lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InFlight {
    /// Nothing: the mic was idle.
    Nothing,
    /// An utterance was open (its audio is kept and closed).
    Utterance,
    /// A partial transcript request was in flight (its result is discarded).
    PartialRequest,
}

/// The result of a device loss.
#[derive(Debug, Clone, PartialEq)]
pub struct LossReport {
    /// The events to send to the TUI, in order.
    pub events: Vec<Event>,
    /// The device capture continues on, or None when there is none.
    pub capturing_on: Option<String>,
    /// Whether voice turns off (no device at all).
    pub voice_off: bool,
    /// Whether the open utterance is kept and closed (F14: not dropped).
    pub utterance_kept: bool,
    /// Whether an in-flight partial result is discarded.
    pub partial_discarded: bool,
}

/// Reacts to the loss of the device `lost`, with `available` devices still present. The default device is the fallback
/// when it is present; otherwise the first one listed. With none, voice turns off (VM-151). An open utterance is kept and
/// closed (F14); an in-flight partial of the lost device is discarded.
#[must_use]
pub fn on_device_lost(lost: &str, available: &[String], in_flight: InFlight) -> LossReport {
    let mut events = vec![Event::Device {
        event: "lost".into(),
        name: lost.to_owned(),
    }];
    let fallback = available
        .iter()
        .find(|name| name.as_str() == "default")
        .or_else(|| available.first())
        .cloned();
    if let Some(name) = &fallback {
        events.push(Event::Device {
            event: "fallback".into(),
            name: name.clone(),
        });
    }
    LossReport {
        events,
        voice_off: fallback.is_none(),
        capturing_on: fallback,
        utterance_kept: in_flight == InFlight::Utterance,
        partial_discarded: in_flight == InFlight::PartialRequest,
    }
}
