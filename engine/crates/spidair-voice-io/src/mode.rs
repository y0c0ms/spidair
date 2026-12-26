//! Mode selection (VM-07, VM-154, VM-180, F9): open mic and barge-in only with a healthy canceller; push to talk
//! otherwise, and always on Windows until a probe passes on that machine.
//!
//! `select` is the whole rule: open mic only when the canceller check is `ok` (and, on Windows, a probe has passed on this
//! machine); push to talk otherwise, with the line the strip shows.

/// The platform the helper runs on (the Windows flag is a fake in the tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Linux with the `PipeWire` echo-cancel module.
    Linux,
    /// Windows (no measured canceller until a probe passes, VM-180).
    Windows,
}

/// The listening mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Open mic with barge-in.
    OpenMic,
    /// Push to talk only.
    PushToTalk,
}

/// What the strip is allowed to offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// The mode in use.
    pub mode: Mode,
    /// Whether open mic is offered.
    pub open_mic_offered: bool,
    /// Whether barge-in is offered.
    pub barge_in_offered: bool,
    /// The line the strip shows, when the mode is not the default.
    pub notice: Option<String>,
}

/// Selects the mode from the canceller state `aec` (`ok`, `missing` or `failed`) and whether a probe passed on this
/// machine (only Windows uses it).
#[must_use]
pub fn select(platform: Platform, aec: &str, windows_probe_passed: bool) -> Offer {
    let measured = match platform {
        Platform::Linux => true,
        Platform::Windows => windows_probe_passed,
    };
    if aec == "ok" && measured {
        return Offer {
            mode: Mode::OpenMic,
            open_mic_offered: true,
            barge_in_offered: true,
            notice: None,
        };
    }
    let notice = match (platform, aec) {
        (Platform::Windows, _) if !measured => "Push to talk: no echo canceller measured on this machine",
        (_, "failed") => "Push to talk: echo canceller check failed",
        _ => "Push to talk: echo canceller not available",
    };
    Offer {
        mode: Mode::PushToTalk,
        open_mic_offered: false,
        barge_in_offered: false,
        notice: Some(notice.to_owned()),
    }
}
