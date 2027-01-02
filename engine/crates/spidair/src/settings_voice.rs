//! The Voice section of the Settings tab (VM-140 to VM-149, VM-197; design section 13). One Harness group, "Voice", whose
//! rows are the settings the core reads (`spidair_voice::VoiceConfig`), the service and device state, and the actions.
//! Values, ranges and the remote-endpoint rule are the core's: a row reads its key alone through `VoiceConfig::from_map`,
//! and a saved value the core refuses shows the default with the core's message, which names the setting.
//!
//! The rows are built as Settings tab rows ([`SettingRow`]): a toggle, a choice, a number, or buttons. The tab has no kind
//! for text, so a URL, a model name, a voice or a device name is shown as the row's value and changed in settings.json.
//! Each row has a keyboard route (the tab's cursor stops on it; test `vm197_every_row_is_a_stop_of_the_keyboard_cursor`)
//! and a voice route ([`route`]: "open voice settings", then the row's spoken name, "set speed to 1.25", "turn barge-in
//! off"). The Test buttons call the speech clients through the traits of `spidair_voice` and a [`Reachability`] probe; the
//! production clients are not built (see the change record), so the buttons report that they cannot run.

#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the voice route, the Test functions and the log removal are called by the speech runtime, which is not built yet; the tab uses the rows only"
    )
)]

use std::collections::HashMap;
use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use spidair_tui::settings::{Button, RowKind, SaveKey, Section, SettingRow, Tone, number_value};
use spidair_voice::config::SYSTEM_DEVICE;
use spidair_voice::{
    AecState, ConfigError, Generation, ModeSetting, Pcm, PlaybackSink, Speed, SttClient, SttError, TtsClient, TtsError,
    VoiceConfig,
};

/// The group the rows sit in.
const GROUP: &str = "Voice";

/// The sentence the Test voice button speaks (VM-144).
pub(crate) const BUILT_IN_SENTENCE: &str = "Voice check: the speech service is working.";

/// The directory under the agent dir where the voice logs are written, and the files of it that "Delete voice logs"
/// removes (the metrics lines and the log lines, VM-113, VM-160). The session file is not among them (VM-149).
const VOICE_DIR: &str = "voice";
const VOICE_LOG_FILES: [&str; 2] = ["metrics.jsonl", "voice.log"];

/// How long a reachability probe waits for a connection (VM-144).
const PROBE_TIMEOUT: Duration = Duration::from_millis(300);

/// Whether a service URL answers: a connection to its host and port. A probe is run for local endpoints only when the
/// settings tab is built, so opening the tab never waits on a remote host; a remote endpoint is probed by its Test button.
pub(crate) trait Reachability {
    /// `Ok` when the URL's port accepts a connection, else the reason in a few words.
    fn check(&self, url: &str) -> Result<(), String>;

    /// The result to show now: `None` while it is not known yet. A probe that answers at once returns its check.
    fn status(&self, url: &str) -> Option<Result<(), String>> {
        Some(self.check(url))
    }
}

/// How long a probe result is shown before the next build of the rows checks again.
const PROBE_FRESH: Duration = Duration::from_secs(10);

/// One URL's last probe: its result (none before the first ends), when it ended, and whether a probe runs now.
#[derive(Default)]
struct ProbeEntry {
    result: Option<Result<(), String>>,
    at: Option<Instant>,
    running: bool,
}

/// The probe the Settings tab uses: the rows are built on every refresh of the screen, so they never wait on the
/// network. They show the last result; a missing or stale one is checked on a background thread with `TcpReachability`
/// and shown on a later refresh.
pub(crate) struct CachedReachability;

fn probe_cache() -> &'static Mutex<HashMap<String, ProbeEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, ProbeEntry>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

impl Reachability for CachedReachability {
    fn check(&self, url: &str) -> Result<(), String> {
        TcpReachability.check(url)
    }

    fn status(&self, url: &str) -> Option<Result<(), String>> {
        let mut cache = probe_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = cache.entry(url.to_owned()).or_default();
        let stale = entry.at.is_none_or(|at| at.elapsed() >= PROBE_FRESH);
        if stale && !entry.running {
            entry.running = true;
            let url = url.to_owned();
            std::thread::spawn(move || {
                let result = TcpReachability.check(&url);
                let mut cache = probe_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let entry = cache.entry(url).or_default();
                entry.result = Some(result);
                entry.at = Some(Instant::now());
                entry.running = false;
            });
        }
        entry.result.clone()
    }
}

/// The production probe: a TCP connection to the URL's host and port.
pub(crate) struct TcpReachability;

impl Reachability for TcpReachability {
    fn check(&self, url: &str) -> Result<(), String> {
        let (host, port) = host_and_port(url).ok_or("the URL names no host")?;
        let addrs = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|_| "the host does not resolve".to_owned())?;
        for addr in addrs {
            if TcpStream::connect_timeout(&addr, PROBE_TIMEOUT).is_ok() {
                return Ok(());
            }
        }
        Err("nothing answers on the port".to_owned())
    }
}

/// The host and port of a URL: the scheme sets the default port (http 80, https 443), a bracketed IPv6 host is unwrapped.
fn host_and_port(url: &str) -> Option<(String, u16)> {
    let url = url.trim();
    let (scheme, rest) = match url.split_once("://") {
        Some((scheme, rest)) => (scheme.to_ascii_lowercase(), rest),
        None => ("http".to_owned(), url),
    };
    let default = if scheme == "https" { 443 } else { 80 };
    let host_port = rest.split(['/', '?', '#']).next()?;
    let authority = host_port.rsplit_once('@').map_or(host_port, |(_, host)| host);
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (host, tail) = bracketed.split_once(']')?;
        (host, tail.strip_prefix(':'))
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) if !host.contains(':') => (host, Some(port)),
            _ => (authority, None),
        }
    };
    if host.is_empty() {
        return None;
    }
    let port = match port {
        Some(text) => text.parse().ok()?,
        None => default,
    };
    Some((host.to_owned(), port))
}

/// The canceller's last check, as the runtime reports it (VM-145). `None` fields are shown as not checked.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct CancellerCheck {
    /// The state of the canceller: ok, missing or failed.
    pub(crate) state: Option<AecState>,
    /// The echo return loss enhancement the probe measured, in dB.
    pub(crate) erle_db: Option<f64>,
    /// When the check ran, as the runtime writes it.
    pub(crate) at: Option<String>,
}

/// The Voice rows for settings.json `settings`: the core's readings, the local probes of the endpoints, and the
/// canceller as not checked (the runtime reports it; see [`rows_with`]).
pub(crate) fn rows(settings: &Value) -> Vec<SettingRow> {
    rows_with(settings, &CachedReachability, &CancellerCheck::default())
}

/// The Voice rows with the given probe and canceller check. Tests pass a fake probe; the runtime passes its own check.
pub(crate) fn rows_with(settings: &Value, reach: &dyn Reachability, canceller: &CancellerCheck) -> Vec<SettingRow> {
    let saved = voice_keys(settings);
    let mut rows = listening_speech_and_service_rows(settings, &saved, reach);
    rows.extend(device_wake_and_privacy_rows(&saved, canceller));
    // VM-133: a non-local endpoint without the allow is refused as a whole; the message names the allow setting, so it
    // is shown on that row.
    if let Some(message) = remote_endpoint_error(&saved)
        && let Some(row) = rows.iter_mut().find(|row| row.id == "voice.allowRemoteEndpoints")
    {
        row.warn = Some(message);
    }
    rows
}

/// The Listening, Speech and Services rows.
fn listening_speech_and_service_rows(
    settings: &Value,
    saved: &Map<String, Value>,
    reach: &dyn Reachability,
) -> Vec<SettingRow> {
    vec![
        // Listening (VM-07, VM-13, VM-51, VM-154).
        toggle_row(
            saved,
            "voice.startWithVoice",
            "Start with voice",
            |c| c.start_with_voice,
            "Voice starts with the session. Off by default.",
        ),
        mode_row(saved),
        number_row(
            saved,
            "voice.silenceMs",
            "Silence window (ms)",
            |c| c.silence_ms,
            (600.0, 5000.0, 100.0),
            "Silence that ends an utterance, from 600 to 5000 ms.",
        ),
        toggle_row(
            saved,
            "voice.bargeIn",
            "Barge-in",
            |c| c.barge_in,
            "Speaking over the answer stops it. On speakers the echo canceller is switched on for this by itself.",
        ),
        toggle_row(
            saved,
            "voice.bargeInWithoutCanceller",
            "Barge-in without canceller",
            |c| c.barge_in_without_canceller,
            "Headphones and speakers are told apart by themselves, and speakers always get the echo canceller. On: an output that does not say what it is counts as headphones when no canceller can be loaded for it.",
        ),
        toggle_row(
            saved,
            "voice.ignoreOtherAudio",
            "Ignore other audio",
            |c| c.ignore_other_audio,
            "What other programs play on the speakers, a podcast or music, is not taken for your words.",
        ),
        // Speech (VM-37, VM-30, VM-96, VM-142, VM-64).
        speed_row(saved),
        toggle_row(
            saved,
            "voice.acknowledge",
            "Acknowledgements",
            |c| c.acknowledge,
            "Voice says it is on it when a tool starts or the answer is slow, and now and then on long work.",
        ),
        number_row(
            saved,
            "voice.spokenProgressSec",
            "Spoken progress interval (s)",
            |c| c.spoken_progress_sec,
            (10.0, 300.0, 10.0),
            "Silence on long work before voice says it is still on it (longer each time), from 10 to 300 seconds.",
        ),
        // Services (VM-20, VM-38, VM-133, VM-143, VM-144, VM-197).
        endpoint_row(saved, reach, "voice.sttUrl", "Speech-to-text URL", EndpointKind::Stt),
        info_row(
            "voice.sttModel",
            "Speech-to-text model",
            saved_text(settings, "sttModel").unwrap_or_else(|| "server default".to_owned()),
            "The model name sent to the speech-to-text service. Changed in settings.json (voice.sttModel).",
            None,
        ),
        endpoint_row(saved, reach, "voice.ttsUrl", "Text-to-speech URL", EndpointKind::Tts),
        info_row(
            "voice.voice",
            "Speech voice",
            read(saved, "voice.voice").map_or_else(|_| spidair_voice::config::DEFAULT_VOICE.to_owned(), |c| c.voice),
            "The voice that speaks. The default is am_michael. Changed in settings.json (voice.voice).",
            None,
        ),
        toggle_row(
            saved,
            "voice.allowRemoteEndpoints",
            "Allow remote endpoints",
            |c| c.allow_remote_endpoints,
            "Lets the speech endpoints be non-local hosts. Your voice and the transcripts then cross the network unencrypted (http only). Off keeps audio on this machine.",
        ),
    ]
}

/// The Devices, Wake word and Privacy rows.
fn device_wake_and_privacy_rows(saved: &Map<String, Value>, canceller: &CancellerCheck) -> Vec<SettingRow> {
    vec![
        // Devices (VM-145, VM-154).
        device_row(
            saved,
            "voice.inputDevice",
            "Microphone",
            |c| c.input_device.clone(),
            false,
        ),
        device_row(
            saved,
            "voice.outputDevice",
            "Output device",
            |c| c.output_device.clone(),
            true,
        ),
        info_row(
            "voice.echoCanceller",
            "Echo canceller",
            canceller_state(canceller).to_owned(),
            &canceller_note(canceller),
            None,
        ),
        info_row(
            "voice.lastCheck",
            "Last canceller check",
            last_check(canceller),
            "The ERLE the probe measured and the time it ran. Without a healthy canceller voice is push to talk.",
            None,
        ),
        // Wake word (VM-16, VM-17, VM-148).
        info_row(
            "voice.wakeWord",
            "Wake word",
            "not available yet".to_owned(),
            "Not available: nothing listens for \"Hey spidair\" yet. The round button or Alt+V starts voice.",
            None,
        ),
        info_row(
            "voice.wakePhrase",
            "Wake phrase",
            "Hey spidair".to_owned(),
            "The phrase the wake word is to listen for.",
            None,
        ),
        info_row(
            "voice.enrol",
            "Enrol your voice",
            "not available yet".to_owned(),
            "Not available: enrolment of about 20 takes is planned with the wake word.",
            None,
        ),
        // Privacy (VM-113, VM-149, VM-160).
        info_row(
            "voice.debugClips",
            "Keep clips for debugging",
            "not available yet".to_owned(),
            "Not available: no audio clip is kept on disk.",
            None,
        ),
        info_row(
            "voice.privacy.logged",
            "What is logged",
            "timings, counts, rule ids, hashes; no words".to_owned(),
            "The voice log holds times, counts, rule ids and hashes. It holds no words of a turn.",
            None,
        ),
        info_row(
            "voice.privacy.transcripts",
            "Where transcripts are kept",
            "the session file only".to_owned(),
            "Transcripts are kept in the session file and nowhere else.",
            None,
        ),
        action_row(
            "voice.privacy.delete",
            "Delete voice logs",
            "Delete",
            Tone::Ok,
            "voice-delete-logs",
            "Removes the voice metrics and voice log lines. The session file is left in place.",
        ),
    ]
}

/// Whether the voice endpoints are set: `voice.sttUrl` and `voice.ttsUrl` are both non-empty strings. The prompt line shows
/// the mic with voice off only then (VM-48, the app's `with_voice_configured`).
pub(crate) fn configured(voice: &Value) -> bool {
    ["sttUrl", "ttsUrl"].iter().all(|key| {
        voice
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|url| !url.trim().is_empty())
    })
}

/// The voice keys of settings.json in the core's form: the nested `voice` object (`{"voice": {"speed": 1.25}}`) as flat
/// `voice.speed` keys, which is what `VoiceConfig::from_map` reads.
fn voice_keys(settings: &Value) -> Map<String, Value> {
    settings
        .get("voice")
        .and_then(Value::as_object)
        .map(|voice| {
            voice
                .iter()
                .map(|(key, value)| (format!("voice.{key}"), value.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// A text setting of the voice object that the core does not read (the STT model name), when it is saved as text.
fn saved_text(settings: &Value, key: &str) -> Option<String> {
    settings.get("voice")?.get(key)?.as_str().map(str::to_owned)
}

/// The core's reading of one key: the saved value of that key alone (with the allow of remote endpoints, which says
/// whether an address is refused), checked by `VoiceConfig::from_map`. An absent key reads as the default; a refused one
/// gives the core's error.
fn read(saved: &Map<String, Value>, key: &str) -> Result<VoiceConfig, ConfigError> {
    const ALLOW: &str = "voice.allowRemoteEndpoints";
    // An allow that is no switch is its own row's error, not this one's.
    let allow = saved.get(ALLOW).filter(|value| value.is_boolean());
    let single: Map<String, Value> = [(ALLOW, allow), (key, saved.get(key))]
        .into_iter()
        .filter_map(|(key, value)| Some((key.to_owned(), value?.clone())))
        .collect();
    VoiceConfig::from_map(&single)
}

/// The remote-endpoint refusal of the whole settings (VM-133), when the saved endpoints need the allow.
fn remote_endpoint_error(saved: &Map<String, Value>) -> Option<String> {
    match VoiceConfig::from_map(saved) {
        Err(error @ ConfigError::RemoteEndpoint { .. }) => Some(error.to_string()),
        _ => None,
    }
}

/// The row's save path: `voice.startWithVoice` is `["voice", "startWithVoice"]`.
fn save_key(key: &str) -> SaveKey {
    SaveKey::Setting {
        path: key.split('.').map(str::to_owned).collect(),
    }
}

fn row(key: &str, label: &str, kind: RowKind, value: Value, help: &str, warn: Option<String>) -> SettingRow {
    SettingRow {
        id: key.into(),
        section: Section::Harness,
        owner: None,
        group: GROUP.into(),
        label: label.into(),
        kind,
        value,
        help: help.into(),
        warn,
        save: Some(save_key(key)),
    }
}

/// A row that shows a value and has no save key: the tab's buttons row with no button (the value is shown; Enter does
/// nothing). Used for the state of a service, a device, the canceller and the privacy statements.
fn info_row(id: &str, label: &str, value: String, help: &str, warn: Option<String>) -> SettingRow {
    SettingRow {
        id: id.into(),
        section: Section::Harness,
        owner: None,
        group: GROUP.into(),
        label: label.into(),
        kind: RowKind::Buttons(Vec::new()),
        value: Value::String(value),
        help: help.into(),
        warn,
        save: None,
    }
}

/// A row with one action button, which runs `command` (a slash command without the slash).
fn action_row(id: &str, label: &str, button: &str, tone: Tone, command: &str, help: &str) -> SettingRow {
    SettingRow {
        id: id.into(),
        section: Section::Harness,
        owner: None,
        group: GROUP.into(),
        label: label.into(),
        kind: RowKind::Buttons(vec![Button {
            label: button.into(),
            tone,
            command: command.into(),
        }]),
        value: json!(""),
        help: help.into(),
        warn: None,
        save: None,
    }
}

fn toggle_row(
    saved: &Map<String, Value>,
    key: &str,
    label: &str,
    field: fn(&VoiceConfig) -> bool,
    help: &str,
) -> SettingRow {
    let (value, warn) = match read(saved, key) {
        Ok(config) => (field(&config), None),
        Err(error) => (field(&VoiceConfig::default()), Some(error.to_string())),
    };
    row(key, label, RowKind::Toggle, json!(value), help, warn)
}

fn mode_row(saved: &Map<String, Value>) -> SettingRow {
    let key = "voice.mode";
    let (value, warn) = match read(saved, key) {
        Ok(config) => (mode_text(config.mode), None),
        Err(error) => (mode_text(VoiceConfig::default().mode), Some(error.to_string())),
    };
    row(
        key,
        "Listening mode",
        RowKind::Choice(MODES.iter().map(|(text, _)| (*text).to_owned()).collect()),
        json!(value),
        "auto, openMic: the mic listens while voice is on. pushToTalk: it starts muted, and alt+u opens and closes it. A change is used at once.",
        warn,
    )
}

/// The listening modes as the settings file names them, with the spoken form of each (`push to talk` is the spoken one).
const MODES: [(&str, &str); 3] = [
    ("auto", "auto"),
    ("openMic", "open mic"),
    ("pushToTalk", "push to talk"),
];

fn mode_text(mode: ModeSetting) -> &'static str {
    match mode {
        ModeSetting::Auto => "auto",
        ModeSetting::OpenMic => "openMic",
        ModeSetting::PushToTalk => "pushToTalk",
    }
}

/// `voice.speed` (VM-96, VM-142): the row saves to `voice.speed` in settings.json. The core refuses a value outside 0.75 to
/// 2.0, and the row then shows the default with the core's message, which names `voice.speed`.
fn speed_row(saved: &Map<String, Value>) -> SettingRow {
    let key = "voice.speed";
    let (value, warn) = match read(saved, key) {
        Ok(config) => (config.speed.get(), None),
        Err(error) => (VoiceConfig::default().speed.get(), Some(error.to_string())),
    };
    row(
        key,
        "Speed",
        RowKind::Number {
            min: Some(0.75),
            max: Some(2.0),
            step: 0.25,
            whole: false,
        },
        number_value(value),
        "Speech speed, from 0.75 to 2.0. A change is used at once, from the next sentence on.",
        warn,
    )
}

/// A whole-number setting in the core's range: `(min, max, step)` for the row's control.
fn number_row(
    saved: &Map<String, Value>,
    key: &str,
    label: &str,
    field: fn(&VoiceConfig) -> u32,
    (min, max, step): (f64, f64, f64),
    help: &str,
) -> SettingRow {
    let (value, warn) = match read(saved, key) {
        Ok(config) => (f64::from(field(&config)), None),
        Err(error) => (f64::from(field(&VoiceConfig::default())), Some(error.to_string())),
    };
    row(
        key,
        label,
        RowKind::Number {
            min: Some(min),
            max: Some(max),
            step,
            whole: true,
        },
        number_value(value),
        help,
        warn,
    )
}

/// Which speech service a URL row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndpointKind {
    /// The speech-to-text service: its Test button transcribes the built-in clip.
    Stt,
    /// The text-to-speech service: its Test button speaks the built-in sentence.
    Tts,
}

/// A service URL with its status dot (VM-144) and its Test button. The value is the URL (or "not set") and the status:
/// `● reachable`, `● not reachable` (the reason in the warning), or `○ not checked` for a remote endpoint (probed by its
/// Test button). A URL the core refuses shows the core's message.
fn endpoint_row(
    saved: &Map<String, Value>,
    reach: &dyn Reachability,
    key: &str,
    label: &str,
    kind: EndpointKind,
) -> SettingRow {
    let (command, button, help) = match kind {
        EndpointKind::Stt => (
            "voice-test-stt",
            "Test",
            "The speech-to-text service. Test transcribes a short built-in clip through it.",
        ),
        EndpointKind::Tts => (
            "voice-test-tts",
            "Test voice",
            "The text-to-speech service. Test voice speaks a built-in sentence to the output device.",
        ),
    };
    let config = read(saved, key);
    // The URL as saved, so a refused one still shows what was saved.
    let url = saved
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_owned);
    let (status, warn) = match (&config, url.as_deref()) {
        (Err(error), _) => ("○ not checked".to_owned(), Some(error.to_string())),
        (Ok(_), None) => ("not set".to_owned(), None),
        (Ok(config), Some(_)) if spidair_voice::config::https_endpoint(config).is_some() => (
            "● not usable".to_owned(),
            Some("https:// does not work yet: use http://".to_owned()),
        ),
        (Ok(_), Some(url)) if !spidair_voice::is_local_endpoint(url) => ("○ not checked: remote".to_owned(), None),
        (Ok(_), Some(url)) => match reach.status(url) {
            None => ("○ checking".to_owned(), None),
            Some(Ok(())) => ("● reachable".to_owned(), None),
            Some(Err(reason)) => ("● not reachable".to_owned(), Some(reason)),
        },
    };
    let shown = format!("{}  {status}", url.unwrap_or_else(|| "not set".to_owned()));
    SettingRow {
        id: key.into(),
        section: Section::Harness,
        owner: None,
        group: GROUP.into(),
        label: label.into(),
        kind: RowKind::Buttons(vec![Button {
            label: button.into(),
            tone: Tone::Accent,
            command: command.into(),
        }]),
        value: json!(shown),
        help: help.into(),
        warn,
        save: None,
    }
}

/// A device row: the device the setting names, or the system default.
/// One audio device the device rows offer: its node name (the value a row saves) and its description (the row's help).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AudioDevice {
    pub(crate) name: String,
    pub(crate) description: String,
}

/// The audio devices, listed once in the background when the Settings tab first builds its rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AudioDevices {
    /// Microphones: the sources, without the monitors of the sinks (unless no other source exists).
    pub(crate) inputs: Vec<AudioDevice>,
    /// Speakers: the sinks.
    pub(crate) outputs: Vec<AudioDevice>,
}

/// The parsed `pactl -f json list sources|sinks` answer. A source named `*.monitor` is a sink's monitor: it is left out of
/// the microphones unless there is no other source (operator, 2026-12-21).
pub(crate) fn parse_devices(json: &str, sinks: bool) -> Vec<AudioDevice> {
    let items: Vec<AudioDevice> = serde_json::from_str::<Value>(json)
        .ok()
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let name = item.get("name")?.as_str()?.to_owned();
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or(&name)
                .to_owned();
            Some(AudioDevice { name, description })
        })
        .collect();
    if sinks {
        return items;
    }
    let real: Vec<AudioDevice> = items
        .iter()
        .filter(|device| !device.name.ends_with(".monitor"))
        .cloned()
        .collect();
    if real.is_empty() { items } else { real }
}

/// The device choices of a row: the system default first, then the listed devices, then `current` when the list does not
/// have it (a saved device that is not plugged in still shows).
pub(crate) fn device_choices(devices: &[AudioDevice], current: &str) -> Vec<String> {
    let mut choices = vec![SYSTEM_DEVICE.to_owned()];
    choices.extend(devices.iter().map(|device| device.name.clone()));
    if !choices.iter().any(|choice| choice == current) {
        choices.push(current.to_owned());
    }
    choices
}

fn device_cache() -> &'static Mutex<Option<AudioDevices>> {
    static CACHE: OnceLock<Mutex<Option<AudioDevices>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

/// The cached device list, or None while the first listing runs. The listing starts on the first call, on a thread of its
/// own: the tab never waits on the audio server.
fn cached_devices() -> Option<AudioDevices> {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if !STARTED.swap(true, Ordering::SeqCst) {
        std::thread::spawn(|| {
            let list = |what: &str| {
                Command::new("pactl")
                    .args(["-f", "json", "list", what])
                    .output()
                    .ok()
                    .and_then(|out| String::from_utf8(out.stdout).ok())
                    .unwrap_or_default()
            };
            let devices = AudioDevices {
                inputs: parse_devices(&list("sources"), false),
                outputs: parse_devices(&list("sinks"), true),
            };
            *device_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(devices);
        });
    }
    device_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// A device row: a choice of the system default and the listed devices (Enter or right cycles them). The row saves the node
/// name; the help gives the selected device's description. A change is used at once.
fn device_row(
    saved: &Map<String, Value>,
    key: &str,
    label: &str,
    field: fn(&VoiceConfig) -> Option<String>,
    outputs: bool,
) -> SettingRow {
    let (value, warn) = match read(saved, key) {
        Ok(config) => (field(&config), None),
        Err(error) => (None, Some(error.to_string())),
    };
    let current = value.unwrap_or_else(|| SYSTEM_DEVICE.to_owned());
    let devices = cached_devices();
    let list = devices
        .map(|d| if outputs { d.outputs } else { d.inputs })
        .unwrap_or_default();
    let help = if current == SYSTEM_DEVICE {
        "The system's default device.".to_owned()
    } else {
        list.iter().find(|device| device.name == current).map_or_else(
            || "Not in the device list (not plugged in, or not found).".to_owned(),
            |device| device.description.clone(),
        )
    };
    row(
        key,
        label,
        RowKind::Choice(device_choices(&list, &current)),
        json!(current),
        &format!("{help} Enter or right cycles the devices; a change is used at once."),
        warn,
    )
}

/// The canceller state as the row shows it (VM-145): ok, missing, failed, or not checked when no check has run.
fn canceller_state(check: &CancellerCheck) -> &'static str {
    match check.state {
        Some(AecState::Ok) => "ok",
        Some(AecState::Missing) => "missing",
        Some(AecState::Failed) => "failed",
        None => "not checked",
    }
}

/// The help under the canceller row: the push-to-talk note when the canceller is not healthy (VM-154).
fn canceller_note(check: &CancellerCheck) -> String {
    match check.state {
        Some(AecState::Ok) => "The echo canceller is healthy: open mic and barge-in are available.".to_owned(),
        Some(AecState::Missing | AecState::Failed) => {
            "Push to talk: the echo canceller is not healthy, so open mic and barge-in are not offered (VM-154)."
                .to_owned()
        }
        None => {
            "No check has run. The check runs when voice starts; without a healthy canceller voice is push to talk."
                .to_owned()
        }
    }
}

/// The last check's ERLE and time (VM-145).
fn last_check(check: &CancellerCheck) -> String {
    match (check.erle_db, check.at.as_deref()) {
        (Some(erle), Some(at)) => format!("ERLE {erle:.1} dB at {at}"),
        (Some(erle), None) => format!("ERLE {erle:.1} dB"),
        (None, _) => "no check yet".to_owned(),
    }
}

// ---- the Test buttons (VM-144): the clients through traits; fakes in tests, no network and no audio. ----

/// What a Test button shows: the outcome in a few words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TestResult {
    /// The check passed; the text is what it heard or spoke.
    Passed(String),
    /// The check failed; the text is the reason.
    Failed(String),
}

/// The built-in clip the Test button transcribes: 0.5 s of silence at 16 kHz, mono, 16 bit, as a WAV file. The repository
/// holds no recorded speech, so the clip checks that the service answers and returns a transcript.
pub(crate) fn built_in_clip() -> Vec<u8> {
    wav_16k_mono(&vec![0_i16; 8_000])
}

/// A 16 kHz mono 16-bit PCM WAV file of `samples`.
pub(crate) fn wav_16k_mono(samples: &[i16]) -> Vec<u8> {
    let data_len = u32::try_from(samples.len() * 2).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&16_000_u32.to_le_bytes());
    out.extend_from_slice(&32_000_u32.to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// The speech-to-text Test: transcribes the built-in clip through `client`.
pub(crate) fn test_transcribe(client: &dyn SttClient) -> TestResult {
    match client.transcribe(&built_in_clip()) {
        Ok(text) => TestResult::Passed(format!("answered; transcript \"{}\"", text.trim())),
        Err(error) => TestResult::Failed(stt_reason(&error)),
    }
}

/// The text-to-speech Test voice: speaks the built-in sentence through `client` into `sink` (the output device, or the
/// null sink in tests).
pub(crate) fn test_voice(client: &dyn TtsClient, sink: &mut dyn PlaybackSink, voice: &str, speed: Speed) -> TestResult {
    match client.synth(BUILT_IN_SENTENCE, voice, speed) {
        Ok(pcm) => {
            sink.play(Generation(0), &pcm);
            TestResult::Passed(format!("spoke {} samples", pcm.samples.len()))
        }
        Err(error) => TestResult::Failed(tts_reason(&error)),
    }
}

fn stt_reason(error: &SttError) -> String {
    match error {
        SttError::Unavailable => "the speech-to-text service does not answer".to_owned(),
        SttError::Refused(status) => format!("the speech-to-text service refused the clip (status {status})"),
    }
}

fn tts_reason(error: &TtsError) -> String {
    match error {
        TtsError::Unavailable => "the text-to-speech service does not answer".to_owned(),
        TtsError::Refused(status) => format!("the text-to-speech service refused the sentence (status {status})"),
    }
}

/// The production speech clients are not built yet (the speech runtime is a later phase). Their Test buttons report
/// that, instead of claiming a result.
pub(crate) struct NoRuntime;

impl SttClient for NoRuntime {
    fn transcribe(&self, _wav: &[u8]) -> Result<String, SttError> {
        Err(SttError::Unavailable)
    }
}

impl TtsClient for NoRuntime {
    fn synth(&self, _text: &str, _voice: &str, _speed: Speed) -> Result<Pcm, TtsError> {
        Err(TtsError::Unavailable)
    }
}

// ---- "Delete voice logs" (VM-149). ----

/// Removes the voice logs under `agent_dir` (the files of [`VOICE_LOG_FILES`]). A file that is not there is not an error.
/// Returns how many were removed. The session file is not touched.
///
/// # Errors
/// Returns the I/O error of a file that exists and cannot be removed.
pub(crate) fn delete_voice_logs(agent_dir: &Path) -> io::Result<usize> {
    let mut removed = 0;
    for name in VOICE_LOG_FILES {
        match std::fs::remove_file(agent_dir.join(VOICE_DIR).join(name)) {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(removed)
}

// ---- The voice route (VM-197): the phrases a voice command maps to a row. ----

/// The spoken names of the rows: the name a voice phrase uses for each row id (VM-197). Every Voice row has one.
pub(crate) const SPOKEN: [(&str, &str); 28] = [
    ("start with voice", "voice.startWithVoice"),
    ("listening mode", "voice.mode"),
    ("silence window", "voice.silenceMs"),
    ("barge-in", "voice.bargeIn"),
    ("barge-in without canceller", "voice.bargeInWithoutCanceller"),
    ("ignore other audio", "voice.ignoreOtherAudio"),
    ("speed", "voice.speed"),
    ("acknowledgements", "voice.acknowledge"),
    ("spoken progress", "voice.spokenProgressSec"),
    ("speech to text", "voice.sttUrl"),
    ("speech to text model", "voice.sttModel"),
    ("text to speech", "voice.ttsUrl"),
    ("speech voice", "voice.voice"),
    ("remote endpoints", "voice.allowRemoteEndpoints"),
    ("microphone", "voice.inputDevice"),
    ("output device", "voice.outputDevice"),
    ("echo canceller", "voice.echoCanceller"),
    ("canceller check", "voice.lastCheck"),
    ("wake word", "voice.wakeWord"),
    ("wake phrase", "voice.wakePhrase"),
    ("enrol your voice", "voice.enrol"),
    ("keep clips", "voice.debugClips"),
    ("what is logged", "voice.privacy.logged"),
    ("where transcripts are kept", "voice.privacy.transcripts"),
    ("delete voice logs", "voice.privacy.delete"),
    ("open voice settings", "voice"),
    ("test speech to text", "voice.sttUrl#test"),
    ("test text to speech", "voice.ttsUrl#test"),
];

/// What a voice phrase does in the Voice section.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum VoiceRoute {
    /// "open voice settings": the Settings tab on the Voice rows.
    Open,
    /// "\<row name\>": the cursor goes to the row, and its value is read back.
    Focus(String),
    /// `"set <name> to <value>"` or `"turn <name> on|off"`: the row takes the value; the host saves it at its save key.
    Set {
        /// The row's id.
        id: String,
        /// The value, as the row saves it.
        value: Value,
    },
    /// "test speech to text" or "test text to speech": the row's Test button runs its command.
    Press {
        /// The row's id.
        id: String,
        /// The slash command of the button, without the slash.
        command: String,
    },
}

/// Maps a spoken phrase to a route in the Voice rows. A number or a choice is checked by the core (or the row's options)
/// before it is routed, so a refused value gives the core's message, which names the setting (VM-142).
///
/// # Errors
/// Returns the reason when the phrase names no Voice row, the row takes no value by voice, or the value is refused.
pub(crate) fn route(utterance: &str, rows: &[SettingRow]) -> Result<VoiceRoute, String> {
    let text = utterance.trim().trim_end_matches('.').to_lowercase();
    if text == "open voice settings" {
        return Ok(VoiceRoute::Open);
    }
    if let Some(name) = text.strip_prefix("test ") {
        let id = spoken_id(&format!("test {name}"))?;
        return press(&id, rows);
    }
    if let Some(rest) = text.strip_prefix("turn ") {
        let (name, on) = if let Some(name) = rest.strip_suffix(" on") {
            (name, true)
        } else if let Some(name) = rest.strip_suffix(" off") {
            (name, false)
        } else {
            return Err("say turn <name> on or turn <name> off".to_owned());
        };
        let id = spoken_id(name)?;
        return set_value(&id, json!(on), rows);
    }
    if let Some(rest) = text.strip_prefix("set ") {
        let (name, value) = rest
            .split_once(" to ")
            .ok_or_else(|| "say set <name> to <value>".to_owned())?;
        let id = spoken_id(name)?;
        return set_text(&id, value.trim(), rows);
    }
    let id = spoken_id(&text)?;
    if rows.iter().any(|row| row.id == id) {
        Ok(VoiceRoute::Focus(id))
    } else {
        Err(format!("{text} is not a row of the Voice section"))
    }
}

/// The row id a spoken name stands for (the Test phrases map to the row's Test button, see [`press`]).
fn spoken_id(name: &str) -> Result<String, String> {
    SPOKEN
        .iter()
        .find(|(spoken, _)| *spoken == name)
        .map(|(_, id)| (*id).to_owned())
        .ok_or_else(|| format!("no Voice setting is called {name}"))
}

fn press(id: &str, rows: &[SettingRow]) -> Result<VoiceRoute, String> {
    let id = id.trim_end_matches("#test");
    let row = find(rows, id)?;
    match &row.kind {
        RowKind::Buttons(buttons) => buttons
            .first()
            .map(|button| VoiceRoute::Press {
                id: id.to_owned(),
                command: button.command.clone(),
            })
            .ok_or_else(|| format!("{} has no test", row.label)),
        _ => Err(format!("{} has no test", row.label)),
    }
}

fn find<'a>(rows: &'a [SettingRow], id: &str) -> Result<&'a SettingRow, String> {
    rows.iter()
        .find(|row| row.id == id)
        .ok_or_else(|| format!("{id} is not a row of the Voice section"))
}

/// A toggle set by voice: `on` or `off` as the value.
fn set_value(id: &str, value: Value, rows: &[SettingRow]) -> Result<VoiceRoute, String> {
    let row = find(rows, id)?;
    match row.kind {
        RowKind::Toggle => Ok(VoiceRoute::Set {
            id: id.to_owned(),
            value,
        }),
        _ => Err(format!("{} is not on or off", row.label)),
    }
}

/// A value said after `"set <name> to"`: a number (checked by the core), a listening mode (spoken as `push to talk`), or a
/// toggle (`on` or `off`).
fn set_text(id: &str, value: &str, rows: &[SettingRow]) -> Result<VoiceRoute, String> {
    let row = find(rows, id)?;
    match &row.kind {
        RowKind::Number { .. } => {
            let number: f64 = value
                .parse()
                .map_err(|_| format!("{} needs a number, got {value}", row.label))?;
            let key = id;
            let single: Map<String, Value> = [(key.to_owned(), json!(number))].into_iter().collect();
            VoiceConfig::from_map(&single).map_err(|error| error.to_string())?;
            Ok(VoiceRoute::Set {
                id: id.to_owned(),
                value: number_value(number),
            })
        }
        RowKind::Choice(options) => {
            let spoken = MODES.iter().find(|(_, spoken)| *spoken == value).map(|(text, _)| *text);
            let chosen = spoken.unwrap_or(value);
            if options.iter().any(|option| option == chosen) {
                Ok(VoiceRoute::Set {
                    id: id.to_owned(),
                    value: json!(chosen),
                })
            } else {
                Err(format!("{} is one of {}", row.label, options.join(", ")))
            }
        }
        RowKind::Toggle => match value {
            "on" => Ok(VoiceRoute::Set {
                id: id.to_owned(),
                value: json!(true),
            }),
            "off" => Ok(VoiceRoute::Set {
                id: id.to_owned(),
                value: json!(false),
            }),
            _ => Err(format!("{} is on or off", row.label)),
        },
        RowKind::Buttons(_) | RowKind::Pin | RowKind::NamedChoice(_) => {
            Err(format!("{} is not set by voice", row.label))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use spidair_tui::settings::SettingsPage;

    /// A listener that is closed at once: its port refuses, so the probe ends quickly and says why.
    fn refused_url() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        drop(listener);
        format!("http://127.0.0.1:{port}")
    }

    #[test]
    fn the_rows_never_wait_on_the_probe_and_show_its_result_on_a_later_build() {
        // The rows are built on every refresh of the screen: the first build shows "checking" without waiting.
        let url = refused_url();
        let start = Instant::now();
        assert_eq!(CachedReachability.status(&url), None, "unknown on the first build");
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "the build waited: {:?}",
            start.elapsed()
        );
        let shown = (0..200).find_map(|_| {
            std::thread::sleep(Duration::from_millis(10));
            CachedReachability.status(&url)
        });
        assert!(
            matches!(shown, Some(Err(_))),
            "a later build shows the refusal: {shown:?}"
        );
    }

    /// A probe that answers for the listed URLs and refuses the others.
    struct Fake {
        up: Vec<&'static str>,
    }

    impl Reachability for Fake {
        fn check(&self, url: &str) -> Result<(), String> {
            if self.up.contains(&url) {
                Ok(())
            } else {
                Err("nothing answers on the port".to_owned())
            }
        }
    }

    /// A probe that must not be asked: a test that opens the tab fails if it is.
    struct MustNotProbe;

    impl Reachability for MustNotProbe {
        fn check(&self, url: &str) -> Result<(), String> {
            panic!("the probe was asked for {url}")
        }
    }

    fn find_row<'a>(rows: &'a [SettingRow], id: &str) -> &'a SettingRow {
        rows.iter()
            .find(|row| row.id == id)
            .unwrap_or_else(|| panic!("no row {id}"))
    }

    /// A number row's value as a float (the row stores whole numbers as integers).
    fn num(row: &SettingRow) -> f64 {
        row.value.as_f64().unwrap_or(f64::NAN)
    }

    fn defaults() -> Vec<SettingRow> {
        rows_with(&json!({}), &MustNotProbe, &CancellerCheck::default())
    }

    #[test]
    fn vm48_the_mic_needs_both_endpoints_set() {
        assert!(!configured(&json!({})), "no endpoints");
        assert!(
            !configured(&json!({"sttUrl": "https://stt.example.com/v1"})),
            "one endpoint"
        );
        assert!(
            !configured(&json!({"sttUrl": " ", "ttsUrl": "https://tts.example.com/v1"})),
            "a blank one"
        );
        assert!(configured(
            &json!({"sttUrl": "https://stt.example.com/v1", "ttsUrl": "https://tts.example.com/v1"})
        ));
    }

    #[test]
    fn vm140_voice_group_lists_the_design_defaults() {
        let rows = defaults();
        assert!(
            rows.iter()
                .all(|row| row.group == GROUP && row.section == Section::Harness)
        );
        assert_eq!(
            find_row(&rows, "voice.startWithVoice").value,
            json!(false),
            "start with voice is off"
        );
        assert_eq!(
            find_row(&rows, "voice.wakeWord").value,
            json!("not available yet"),
            "nothing listens for the wake word (VM-16)"
        );
        assert!(
            (num(find_row(&rows, "voice.speed")) - 1.0).abs() < f64::EPSILON,
            "speed is 1.0"
        );
        assert_eq!(find_row(&rows, "voice.acknowledge").value, json!(true));
        assert_eq!(find_row(&rows, "voice.bargeIn").value, json!(true));
        assert_eq!(find_row(&rows, "voice.bargeInWithoutCanceller").value, json!(false));
        assert_eq!(find_row(&rows, "voice.allowRemoteEndpoints").value, json!(false));
        assert_eq!(
            find_row(&rows, "voice.debugClips").value,
            json!("not available yet"),
            "no audio clip is kept on disk"
        );
        assert!((num(find_row(&rows, "voice.silenceMs")) - 2000.0).abs() < f64::EPSILON);
        assert!((num(find_row(&rows, "voice.spokenProgressSec")) - 30.0).abs() < f64::EPSILON);
        assert_eq!(find_row(&rows, "voice.mode").value, json!("auto"));
        assert_eq!(
            find_row(&rows, "voice.voice").value,
            json!("am_michael"),
            "the voice is am_michael (VM-38)"
        );
    }

    #[test]
    fn vm96_speed_row_saves_to_voice_speed_and_reads_back_through_the_core() {
        let settings = json!({"voice": {"speed": 1.25}});
        let rows = rows_with(&settings, &MustNotProbe, &CancellerCheck::default());
        let speed = find_row(&rows, "voice.speed");
        assert_eq!(
            speed.save,
            Some(SaveKey::Setting {
                path: vec!["voice".into(), "speed".into()]
            })
        );
        assert!((num(speed) - 1.25).abs() < f64::EPSILON, "the saved speed shows");
        let config = VoiceConfig::from_map(&voice_keys(&settings)).expect("1.25 is accepted");
        assert_eq!(
            config.speed,
            Speed::new(1.25).expect("in range"),
            "voice starts at 1.25 after a restart"
        );
    }

    #[test]
    fn vm142_an_out_of_range_speed_shows_the_default_with_a_warning_naming_voice_speed() {
        let rows = rows_with(
            &json!({"voice": {"speed": 3}}),
            &MustNotProbe,
            &CancellerCheck::default(),
        );
        let speed = find_row(&rows, "voice.speed");
        assert!((num(speed) - 1.0).abs() < f64::EPSILON, "the default shows");
        let warn = speed.warn.clone().unwrap_or_default();
        assert!(warn.contains("voice.speed"), "the warning names the setting: {warn}");
    }

    #[test]
    fn vm133_a_remote_endpoint_without_the_allow_warns_on_the_allow_row() {
        let rows = rows_with(
            &json!({"voice": {"sttUrl": "https://stt.example.com/v1"}}),
            &MustNotProbe,
            &CancellerCheck::default(),
        );
        let allow = find_row(&rows, "voice.allowRemoteEndpoints");
        let warn = allow.warn.clone().unwrap_or_default();
        assert!(
            warn.contains("voice.allowRemoteEndpoints"),
            "the warning names the allow: {warn}"
        );
        let stt = find_row(&rows, "voice.sttUrl");
        assert!(
            stt.value.as_str().unwrap_or_default().contains("not checked"),
            "a remote endpoint that the allow refuses is not probed when the tab opens"
        );
    }

    /// An allowed remote address was shown as refused, on its own row.
    #[test]
    fn a_remote_endpoint_with_the_allow_is_not_refused_and_https_is_named_as_not_working() {
        let row = |url: &str, allow: &Value| {
            let rows = rows_with(
                &json!({"voice": {"sttUrl": url, "allowRemoteEndpoints": allow}}),
                &MustNotProbe,
                &CancellerCheck::default(),
            );
            let row = find_row(&rows, "voice.sttUrl");
            (row.value.as_str().unwrap_or_default().to_owned(), row.warn.clone())
        };
        let (value, warn) = row("http://stt.example.com:9000", &json!(true));
        assert!(value.contains("not checked: remote"), "{value}");
        assert_eq!(warn, None);
        assert!(row("http://stt.example.com:9000", &json!(false)).1.is_some());
        let (value, warn) = row("https://stt.example.com", &json!(true));
        assert!(value.contains("not usable"), "{value}");
        assert!(warn.is_some_and(|w| w.contains("use http://")));
        // A broken allow is that row's error, not this one's.
        assert_eq!(row("", &json!("yes")).1, None);
    }

    #[test]
    fn vm140_a_toggle_saved_on_shows_on() {
        let rows = defaults_with(&json!({"voice": {"startWithVoice": true, "wakeWord": true, "debugClips": true}}));
        assert_eq!(find_row(&rows, "voice.startWithVoice").value, json!(true));
        assert!(find_row(&rows, "voice.startWithVoice").warn.is_none());
        // Two settings nothing reads: they are not shown as working, whatever is saved.
        for id in ["voice.wakeWord", "voice.debugClips"] {
            let row = find_row(&rows, id);
            assert_eq!(row.value, json!("not available yet"), "{id}");
            assert!(row.help.starts_with("Not available"), "{id}");
        }
    }

    fn defaults_with(settings: &Value) -> Vec<SettingRow> {
        rows_with(settings, &MustNotProbe, &CancellerCheck::default())
    }

    // ---- VM-144: services ----

    #[test]
    fn vm144_an_unreachable_stt_service_shows_a_red_dot_and_the_reason() {
        let settings = json!({"voice": {"sttUrl": "http://127.0.0.1:9000"}});
        let rows = rows_with(&settings, &Fake { up: vec![] }, &CancellerCheck::default());
        let stt = find_row(&rows, "voice.sttUrl");
        assert!(stt.value.as_str().unwrap_or_default().contains("● not reachable"));
        assert_eq!(stt.warn.as_deref(), Some("nothing answers on the port"));
    }

    #[test]
    fn vm144_a_reachable_tts_service_shows_the_dot_and_its_test_button() {
        let settings = json!({"voice": {"ttsUrl": "http://127.0.0.1:8880"}});
        let rows = rows_with(
            &settings,
            &Fake {
                up: vec!["http://127.0.0.1:8880"],
            },
            &CancellerCheck::default(),
        );
        let tts = find_row(&rows, "voice.ttsUrl");
        assert!(tts.value.as_str().unwrap_or_default().contains("● reachable"));
        assert_eq!(
            tts.kind,
            RowKind::Buttons(vec![Button {
                label: "Test voice".into(),
                tone: Tone::Accent,
                command: "voice-test-tts".into(),
            }])
        );
    }

    #[test]
    fn vm144_an_unset_url_is_not_probed() {
        let rows = rows_with(&json!({}), &MustNotProbe, &CancellerCheck::default());
        assert!(
            find_row(&rows, "voice.sttUrl")
                .value
                .as_str()
                .unwrap_or_default()
                .contains("not set")
        );
    }

    #[test]
    fn vm144_the_stt_test_transcribes_the_built_in_clip_through_the_client() {
        struct Heard {
            clip_bytes: std::cell::Cell<usize>,
        }
        impl SttClient for Heard {
            fn transcribe(&self, wav: &[u8]) -> Result<String, SttError> {
                self.clip_bytes.set(wav.len());
                Ok("hello".into())
            }
        }
        let client = Heard {
            clip_bytes: std::cell::Cell::new(0),
        };
        let result = test_transcribe(&client);
        assert_eq!(
            client.clip_bytes.get(),
            44 + 16_000,
            "the built-in clip is 0.5 s of 16 kHz mono"
        );
        assert_eq!(result, TestResult::Passed("answered; transcript \"hello\"".into()));
    }

    #[test]
    fn vm144_a_stt_that_does_not_answer_fails_the_test_with_its_reason() {
        assert_eq!(
            test_transcribe(&NoRuntime),
            TestResult::Failed("the speech-to-text service does not answer".into()),
            "the production client is not built: the test reports it, claims no transcript"
        );
    }

    #[test]
    fn vm144_the_tts_test_speaks_the_built_in_sentence_into_the_null_sink() {
        struct Sink {
            played: usize,
        }
        impl PlaybackSink for Sink {
            fn play(&mut self, _generation: Generation, pcm: &Pcm) {
                self.played += pcm.samples.len();
            }
            fn stop(&mut self, _generation: Generation) {}
            fn gate(&mut self, _on: bool) {}
        }
        struct Speaks {
            seen: std::cell::RefCell<Vec<(String, String, Speed)>>,
        }
        impl TtsClient for Speaks {
            fn synth(&self, text: &str, voice: &str, speed: Speed) -> Result<Pcm, TtsError> {
                self.seen.borrow_mut().push((text.into(), voice.into(), speed));
                Ok(Pcm {
                    sample_rate_hz: 24_000,
                    samples: vec![0; 2_400],
                })
            }
        }
        let client = Speaks {
            seen: std::cell::RefCell::new(Vec::new()),
        };
        let mut sink = Sink { played: 0 };
        let speed = Speed::new(1.25).expect("in range");
        let result = test_voice(&client, &mut sink, "am_michael", speed);
        assert_eq!(result, TestResult::Passed("spoke 2400 samples".into()));
        assert_eq!(sink.played, 2_400, "the null sink received the samples");
        let seen = client.seen.borrow();
        assert_eq!(seen[0].0, BUILT_IN_SENTENCE);
        assert_eq!(seen[0].1, "am_michael");
        assert_eq!(seen[0].2, speed, "the test speaks at the speed the row shows");
    }

    #[test]
    fn vm144_a_tts_that_refuses_fails_the_test_and_plays_nothing() {
        struct Refuses;
        impl TtsClient for Refuses {
            fn synth(&self, _text: &str, _voice: &str, _speed: Speed) -> Result<Pcm, TtsError> {
                Err(TtsError::Refused(503))
            }
        }
        struct Silent(usize);
        impl PlaybackSink for Silent {
            fn play(&mut self, _generation: Generation, _pcm: &Pcm) {
                self.0 += 1;
            }
            fn stop(&mut self, _generation: Generation) {}
            fn gate(&mut self, _on: bool) {}
        }
        let mut sink = Silent(0);
        let result = test_voice(&Refuses, &mut sink, "am_michael", Speed::default());
        assert_eq!(
            result,
            TestResult::Failed("the text-to-speech service refused the sentence (status 503)".into())
        );
        assert_eq!(sink.0, 0);
    }

    // ---- VM-145: devices and the canceller ----

    #[test]
    fn vm145_devices_show_the_chosen_device_or_the_system_default() {
        let rows = defaults();
        assert_eq!(find_row(&rows, "voice.inputDevice").value, json!("system default"));
        let chosen = rows_with(
            &json!({"voice": {"inputDevice": "USB mic", "outputDevice": "Speakers"}}),
            &MustNotProbe,
            &CancellerCheck::default(),
        );
        assert_eq!(find_row(&chosen, "voice.inputDevice").value, json!("USB mic"));
        assert_eq!(find_row(&chosen, "voice.outputDevice").value, json!("Speakers"));
    }

    #[test]
    fn vm145_a_missing_canceller_shows_missing_and_the_push_to_talk_note() {
        let check = CancellerCheck {
            state: Some(AecState::Missing),
            erle_db: None,
            at: None,
        };
        let rows = rows_with(&json!({}), &MustNotProbe, &check);
        let state = find_row(&rows, "voice.echoCanceller");
        assert_eq!(state.value, json!("missing"));
        assert!(
            state.help.contains("Push to talk"),
            "the note says push to talk: {}",
            state.help
        );
    }

    #[test]
    fn vm145_the_last_check_shows_erle_and_time() {
        let check = CancellerCheck {
            state: Some(AecState::Ok),
            erle_db: Some(31.46),
            at: Some("2026-12-20 19:00 UTC".into()),
        };
        let rows = rows_with(&json!({}), &MustNotProbe, &check);
        assert_eq!(find_row(&rows, "voice.echoCanceller").value, json!("ok"));
        assert_eq!(
            find_row(&rows, "voice.lastCheck").value,
            json!("ERLE 31.5 dB at 2026-12-20 19:00 UTC")
        );
        let failed = CancellerCheck {
            state: Some(AecState::Failed),
            ..CancellerCheck::default()
        };
        assert_eq!(
            find_row(&rows_with(&json!({}), &MustNotProbe, &failed), "voice.echoCanceller").value,
            json!("failed")
        );
    }

    #[test]
    fn vm145_without_a_check_the_state_is_not_checked() {
        let rows = defaults();
        assert_eq!(find_row(&rows, "voice.echoCanceller").value, json!("not checked"));
        assert_eq!(find_row(&rows, "voice.lastCheck").value, json!("no check yet"));
    }

    // ---- VM-146, VM-147: listening and speech ----

    #[test]
    fn vm146_listening_rows_show_the_mode_the_silence_window_and_barge_in() {
        let rows = defaults();
        let mode = find_row(&rows, "voice.mode");
        assert_eq!(
            mode.kind,
            RowKind::Choice(vec!["auto".into(), "openMic".into(), "pushToTalk".into()])
        );
        let silence = find_row(&rows, "voice.silenceMs");
        assert_eq!(
            silence.kind,
            RowKind::Number {
                min: Some(600.0),
                max: Some(5000.0),
                step: 100.0,
                whole: true
            }
        );
        assert_eq!(find_row(&rows, "voice.bargeIn").kind, RowKind::Toggle);
        let off = rows_with(
            &json!({"voice": {"bargeIn": false}}),
            &MustNotProbe,
            &CancellerCheck::default(),
        );
        assert_eq!(
            find_row(&off, "voice.bargeIn").value,
            json!(false),
            "barge-in off shows off"
        );
        let saved = rows_with(
            &json!({"voice": {"mode": "pushToTalk", "silenceMs": 900}}),
            &MustNotProbe,
            &CancellerCheck::default(),
        );
        assert_eq!(find_row(&saved, "voice.mode").value, json!("pushToTalk"));
        assert!((num(find_row(&saved, "voice.silenceMs")) - 900.0).abs() < f64::EPSILON);
    }

    #[test]
    fn vm147_the_speed_row_refuses_three_naming_voice_speed() {
        assert!(
            route("set speed to 3", &defaults())
                .unwrap_err()
                .contains("voice.speed"),
            "the refusal names the setting"
        );
    }

    #[test]
    fn vm147_acknowledgements_are_on_by_default() {
        assert_eq!(find_row(&defaults(), "voice.acknowledge").value, json!(true));
    }

    // ---- VM-148: wake word ----

    #[test]
    fn vm148_the_wake_word_is_off_with_its_phrase_and_a_disabled_enrol_row() {
        let rows = defaults();
        assert_eq!(find_row(&rows, "voice.wakeWord").value, json!("not available yet"));
        assert_eq!(find_row(&rows, "voice.wakePhrase").value, json!("Hey spidair"));
        let enrol = find_row(&rows, "voice.enrol");
        assert_eq!(enrol.value, json!("not available yet"));
        assert!(
            enrol.help.contains("about 20 takes"),
            "the reason is shown: {}",
            enrol.help
        );
        assert_eq!(enrol.kind, RowKind::Buttons(Vec::new()), "the row has no action");
    }

    // ---- VM-149: privacy ----

    #[test]
    fn vm149_privacy_rows_say_what_is_logged_and_where_transcripts_are_kept() {
        let rows = defaults();
        assert_eq!(
            find_row(&rows, "voice.privacy.logged").value,
            json!("timings, counts, rule ids, hashes; no words")
        );
        assert_eq!(
            find_row(&rows, "voice.privacy.transcripts").value,
            json!("the session file only")
        );
        assert_eq!(
            find_row(&rows, "voice.privacy.delete").kind,
            RowKind::Buttons(vec![Button {
                label: "Delete".into(),
                tone: Tone::Ok,
                command: "voice-delete-logs".into(),
            }])
        );
    }

    #[test]
    fn vm149_delete_voice_logs_removes_the_logs_and_leaves_the_session_file() {
        let dir = tempfile::tempdir().expect("a temp dir");
        std::fs::create_dir_all(dir.path().join(VOICE_DIR)).expect("the voice dir");
        for name in VOICE_LOG_FILES {
            std::fs::write(dir.path().join(VOICE_DIR).join(name), "{}").expect("a log");
        }
        std::fs::create_dir_all(dir.path().join("sessions")).expect("sessions");
        std::fs::write(dir.path().join("sessions/s1.jsonl"), "{}").expect("the session");
        assert_eq!(delete_voice_logs(dir.path()).expect("deleted"), 2);
        assert_eq!(delete_voice_logs(dir.path()).expect("nothing left is not an error"), 0);
        assert!(dir.path().join("sessions/s1.jsonl").exists(), "the session file stays");
    }

    // ---- VM-197: keyboard and voice routes ----

    #[test]
    fn vm197_every_row_is_a_stop_of_the_keyboard_cursor() {
        let rows = defaults();
        let mut page = SettingsPage::new(rows.clone());
        let shown = page.shown_rows();
        // The page starts on the first row, and each Down goes to the next one.
        for (index, row) in rows.iter().enumerate() {
            assert!(shown.contains(&index), "{} is shown on the tab", row.id);
            assert_eq!(
                page.cursor_row().map(|r| r.id.clone()),
                Some(row.id.clone()),
                "the cursor stops on {}",
                row.id
            );
            page.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        assert!(page.cursor_row().is_none(), "the save-all action follows the last row");
    }

    #[test]
    fn vm197_every_row_has_a_spoken_name_that_routes_to_it() {
        let rows = defaults();
        for row in rows.iter().filter(|row| row.group == GROUP) {
            let name = SPOKEN
                .iter()
                .find(|(_, id)| *id == row.id)
                .map_or_else(|| panic!("{} has no spoken name", row.id), |(name, _)| *name);
            assert_eq!(
                route(name, &rows),
                Ok(VoiceRoute::Focus(row.id.clone())),
                "the name {name} focuses {}",
                row.id
            );
        }
    }

    #[test]
    fn vm197_open_voice_settings_is_a_route() {
        assert_eq!(route("Open voice settings.", &defaults()), Ok(VoiceRoute::Open));
    }

    #[test]
    fn vm197_set_speed_to_1_25_and_turn_barge_in_off_are_routes() {
        let rows = defaults();
        assert_eq!(
            route("set speed to 1.25", &rows),
            Ok(VoiceRoute::Set {
                id: "voice.speed".into(),
                value: number_value(1.25),
            })
        );
        assert_eq!(
            route("turn barge-in off", &rows),
            Ok(VoiceRoute::Set {
                id: "voice.bargeIn".into(),
                value: json!(false),
            })
        );
    }

    #[test]
    fn vm197_every_setting_row_has_a_voice_set_route_with_a_value() {
        let rows = defaults();
        for row in &rows {
            let Some((name, _)) = SPOKEN.iter().find(|(_, id)| *id == row.id) else {
                continue;
            };
            let (phrase, value) = match &row.kind {
                RowKind::Toggle => (format!("turn {name} on"), json!(true)),
                RowKind::Number { min: Some(min), .. } => (format!("set {name} to {min}"), number_value(*min)),
                RowKind::Choice(options) => (format!("set {name} to {}", options[0]), json!(options[0])),
                _ => continue,
            };
            assert_eq!(
                route(&phrase, &rows),
                Ok(VoiceRoute::Set {
                    id: row.id.clone(),
                    value
                }),
                "{phrase:?} sets {}",
                row.id
            );
        }
    }

    #[test]
    fn vm197_the_listening_mode_takes_its_spoken_form() {
        assert_eq!(
            route("set listening mode to push to talk", &defaults()),
            Ok(VoiceRoute::Set {
                id: "voice.mode".into(),
                value: json!("pushToTalk"),
            })
        );
    }

    #[test]
    fn vm197_the_test_phrases_press_the_service_buttons() {
        let rows = defaults();
        assert_eq!(
            route("test speech to text", &rows),
            Ok(VoiceRoute::Press {
                id: "voice.sttUrl".into(),
                command: "voice-test-stt".into(),
            })
        );
        assert_eq!(
            route("test text to speech", &rows),
            Ok(VoiceRoute::Press {
                id: "voice.ttsUrl".into(),
                command: "voice-test-tts".into(),
            })
        );
    }

    #[test]
    fn vm197_a_refused_or_unknown_phrase_gives_a_reason() {
        let rows = defaults();
        assert!(
            route("set silence window to 9000", &rows)
                .unwrap_err()
                .contains("voice.silenceMs")
        );
        assert!(route("turn speed off", &rows).unwrap_err().contains("not on or off"));
        assert!(
            route("set enrol your voice to 1", &rows)
                .unwrap_err()
                .contains("not set by voice")
        );
        assert!(route("make it louder", &rows).is_err());
    }

    #[test]
    fn host_and_port_reads_the_scheme_and_port() {
        assert_eq!(
            host_and_port("http://127.0.0.1:9000/v1"),
            Some(("127.0.0.1".into(), 9000))
        );
        assert_eq!(
            host_and_port("https://stt.example.com"),
            Some(("stt.example.com".into(), 443))
        );
        assert_eq!(host_and_port("localhost:8880"), Some(("localhost".into(), 8880)));
        assert_eq!(host_and_port("http://[::1]:8880"), Some(("::1".into(), 8880)));
        assert_eq!(host_and_port("http://"), None);
    }

    #[test]
    fn wav_header_is_16k_mono_16_bit() {
        let wav = wav_16k_mono(&[1, -1]);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1, "one channel");
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            16_000,
            "sample rate"
        );
        assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16, "bits per sample");
        assert_eq!(wav.len(), 44 + 4);
    }

    /// The fake `pactl -f json list sources` answer: a microphone, a sink's monitor, and a second microphone.
    const FAKE_SOURCES: &str = r#"[
        {"name":"alsa_input.usb-HyperX_SoloCast","description":"HyperX SoloCast"},
        {"name":"alsa_output.speakers.monitor","description":"Monitor of Speakers"},
        {"name":"herdr_clean_source","description":"Herdr clean source"}
    ]"#;

    /// The fake `pactl -f json list sinks` answer.
    const FAKE_SINKS: &str = r#"[{"name":"bluez_output.headset","description":"Headset"},{"name":"alsa_output.speakers","description":"Speakers"}]"#;

    #[test]
    fn microphones_leave_out_monitors_but_keep_them_when_nothing_else_is_there() {
        let mics = parse_devices(FAKE_SOURCES, false);
        let names: Vec<&str> = mics.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["alsa_input.usb-HyperX_SoloCast", "herdr_clean_source"]);
        let only_monitor = r#"[{"name":"x.monitor","description":"Monitor of X"}]"#;
        assert_eq!(
            parse_devices(only_monitor, false).len(),
            1,
            "no other source: the monitor is offered"
        );
        assert!(
            parse_devices("not json", false).is_empty(),
            "a bad answer lists nothing"
        );
    }

    #[test]
    fn speakers_are_the_sinks_and_the_choices_start_with_the_system_default() {
        let speakers = parse_devices(FAKE_SINKS, true);
        assert_eq!(speakers[0].description, "Headset");
        let choices = device_choices(&speakers, "alsa_output.speakers");
        assert_eq!(
            choices,
            ["system default", "bluez_output.headset", "alsa_output.speakers"]
        );
    }

    #[test]
    fn a_saved_device_that_is_not_listed_still_shows_as_a_choice() {
        let mics = parse_devices(FAKE_SOURCES, false);
        let choices = device_choices(&mics, "usb-mic-unplugged");
        assert_eq!(choices.last().map(String::as_str), Some("usb-mic-unplugged"));
        assert_eq!(choices[0], "system default");
    }
}
