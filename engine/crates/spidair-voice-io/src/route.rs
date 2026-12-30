//! Where the live session plays and listens (operator, 2026-12-22): the output device decides whether an echo canceller is
//! needed. Headphones: none, and barge-in is on. Speakers, or a sink that does not say what it is: `PipeWire`'s echo
//! canceller (`module-echo-cancel`, WebRTC) is loaded for the mic, so barge-in works there too. What it takes out of the
//! mic is everything the speakers play, a browser's podcast as well as the reply ([`Canceller::load`]). With the
//! output setting at the system default the route follows the default; with a named device that goes away the speech waits
//! for it and never moves to another.
//!
//! Everything goes through `pactl` (the protocol `PipeWire` serves), as capture and playback go through `parec` and
//! `paplay`. The choice is the pure function [`resolve`]; the rest runs the tool.

use serde::Deserialize;
use std::collections::HashMap;
use std::process::Stdio;

/// The start of the names of the nodes this helper creates; the process id follows, so a crashed helper's module is
/// found and unloaded by the next one.
const EC_SINK: &str = "spidair_voice_ec_sink_";
const EC_SOURCE: &str = "spidair_voice_ec_source_";

/// What plays on a sink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Headphones or a headset: the mic does not hear them.
    Headphones,
    /// Loudspeakers: the mic hears them, so the echo must be cancelled.
    Speakers,
    /// The sink does not say (a virtual or network sink): treated as speakers unless the setting says otherwise.
    Unknown,
}

/// A port of a sink, as `pactl -f json list sinks` writes it.
#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct Port {
    #[serde(default)]
    name: String,
    #[serde(default, rename = "type")]
    kind: String,
}

/// A sink, as `pactl -f json list sinks` writes it.
#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct Sink {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) description: String,
    #[serde(default)]
    properties: HashMap<String, serde_json::Value>,
    #[serde(default)]
    active_port: Option<String>,
    #[serde(default)]
    ports: Vec<Port>,
}

impl Sink {
    fn property(&self, key: &str) -> &str {
        self.properties
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
    }

    /// What plays on this sink: the active port first (a jack moves between line out and headphones on one sink), then
    /// the device's own form factor and icon.
    pub(crate) fn kind(&self) -> Kind {
        if let Some(active) = self.active_port.as_deref() {
            let port = self.ports.iter().find(|p| p.name == active);
            let kind = port.map_or("", |p| p.kind.as_str()).to_ascii_lowercase();
            let name = active.to_ascii_lowercase();
            if matches!(kind.as_str(), "headphones" | "headset" | "handset")
                || name.contains("headphone")
                || name.contains("headset")
            {
                return Kind::Headphones;
            }
            if matches!(kind.as_str(), "speaker" | "line" | "hdmi" | "tv") {
                return Kind::Speakers;
            }
        }
        match self.property("device.form_factor") {
            "headphone" | "headset" | "handset" | "hands-free" => return Kind::Headphones,
            "speaker" | "tv" | "car" | "hifi" | "internal" => return Kind::Speakers,
            _ => {}
        }
        let icon = self.property("device.icon_name");
        if icon.contains("headphone") || icon.contains("headset") {
            return Kind::Headphones;
        }
        if icon.contains("speaker") {
            return Kind::Speakers;
        }
        Kind::Unknown
    }

    /// The name a person knows the device by.
    pub(crate) fn label(&self) -> &str {
        if self.description.is_empty() {
            &self.name
        } else {
            &self.description
        }
    }
}

/// What `pactl` says now.
#[derive(Debug, Clone, Default)]
pub(crate) struct Snapshot {
    pub(crate) sinks: Vec<Sink>,
    pub(crate) sources: Vec<String>,
    pub(crate) default_sink: String,
    pub(crate) default_source: String,
}

/// Where the session plays and listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Route {
    /// The sink speech goes to (before any canceller); `None` while the named output device is gone.
    pub(crate) sink: Option<String>,
    /// The sink's name for a person.
    pub(crate) label: String,
    pub(crate) kind: Kind,
    /// The mic.
    pub(crate) source: Option<String>,
    /// The sink the mic may hear: the session's own, or, with speech on headphones, the default one that the other
    /// programs play on.
    pub(crate) heard: Option<String>,
}

impl Route {
    /// The sink whose sound is taken out of the mic. Without `all` that is the session's own or none: only the reply is
    /// taken out then.
    pub(crate) fn reference(&self, all: bool) -> Option<&str> {
        let heard = self.heard.as_deref()?;
        (all || self.sink.as_deref() == Some(heard)).then_some(heard)
    }

    /// Whether the mic is taken not to hear the sink with no canceller between them. The setting for headphones
    /// (`unknown_is_headphones`) speaks only for a sink that does not say what it is: on the operator's line out it had
    /// the reply interrupt itself (2026-12-27).
    pub(crate) fn is_out_of_hearing(&self, unknown_is_headphones: bool) -> bool {
        self.sink.is_some()
            && match self.kind {
                Kind::Speakers => false,
                Kind::Headphones => true,
                Kind::Unknown => unknown_is_headphones,
            }
    }
}

/// The route for the settings `output` and `input` (`None` is the system default) on what `pactl` says. `previous` is kept
/// while the default points at one of our own nodes, which is no device.
pub(crate) fn resolve(
    snapshot: &Snapshot,
    output: Option<&str>,
    input: Option<&str>,
    previous: Option<&Route>,
) -> Route {
    let ours = |name: &str| name.starts_with(EC_SINK) || name.starts_with(EC_SOURCE);
    let source = input
        .map(str::to_owned)
        .or_else(|| {
            let default = snapshot.default_source.as_str();
            if ours(default) {
                previous.and_then(|p| p.source.clone())
            } else {
                (!default.is_empty()).then(|| default.to_owned())
            }
        })
        // A named mic that is gone falls back to the default (VM-151).
        .filter(|name| snapshot.sources.is_empty() || snapshot.sources.iter().any(|s| s == name))
        .or_else(|| (!snapshot.default_source.is_empty()).then(|| snapshot.default_source.clone()));
    let wanted = match output {
        Some(name) => name,
        None if ours(&snapshot.default_sink) => previous.and_then(|p| p.sink.as_deref()).unwrap_or_default(),
        None => snapshot.default_sink.as_str(),
    };
    let sink_of = |name: &str| snapshot.sinks.iter().find(|s| s.name == name);
    let own = sink_of(wanted);
    let heard = [own, sink_of(&snapshot.default_sink).filter(|s| !ours(&s.name))]
        .into_iter()
        .flatten()
        .find(|s| s.kind() != Kind::Headphones)
        .map(|s| s.name.clone());
    match own {
        Some(sink) => Route {
            sink: Some(sink.name.clone()),
            label: sink.label().to_owned(),
            kind: sink.kind(),
            source,
            heard,
        },
        None => Route {
            sink: None,
            // The description of a device that is gone is the one it had; its node name when it never showed.
            label: previous
                .filter(|p| p.sink.is_none() || p.sink.as_deref() == Some(wanted))
                .map_or_else(|| wanted.to_owned(), |p| p.label.clone()),
            kind: Kind::Unknown,
            source,
            heard: None,
        },
    }
}

fn pactl(args: &[&str]) -> Option<String> {
    let mut command = crate::child::command("pactl").ok()?;
    let out = command.args(args).env("LC_ALL", "C").output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// What `pactl` says now; `None` when it is not there (the session then uses the devices as the settings name them).
pub(crate) fn snapshot() -> Option<Snapshot> {
    let sinks = serde_json::from_str(&pactl(&["-f", "json", "list", "sinks"])?).ok()?;
    let sources = pactl(&["list", "short", "sources"])?
        .lines()
        .filter_map(|line| line.split('\t').nth(1))
        .map(str::to_owned)
        .collect();
    let first = |out: Option<String>| out.unwrap_or_default().trim().to_owned();
    Some(Snapshot {
        sinks,
        sources,
        default_sink: first(pactl(&["get-default-sink"])),
        default_source: first(pactl(&["get-default-source"])),
    })
}

/// Where a canceller runs.
#[derive(Debug)]
enum Loaded {
    /// In a client of the sound server that this helper started, which ends with it.
    Client(std::process::Child),
    /// In the sound server, under this id.
    Module(String),
}

/// A loaded echo canceller; dropping it unloads it.
#[derive(Debug)]
pub(crate) struct Canceller {
    loaded: Loaded,
    /// The sink to play into when what it gets is the reference; `None`: the reference is what the device plays.
    pub(crate) sink: Option<String>,
    /// The source to record from: the mic without the reference.
    pub(crate) source: String,
}

impl Canceller {
    /// Loads the canceller that takes everything `sink` plays out of `mic` (operator, 2026-12-28: a podcast in his browser
    /// became his prompts). It listens to the sink's monitor, so no stream of another program is moved. `None` when that
    /// cannot be loaded: it takes `pw-cli`, for the server's own command has no way to ask for it.
    pub(crate) fn load(mic: &str, sink: &str) -> Option<Self> {
        let source = format!("{EC_SOURCE}{}", std::process::id());
        let client = crate::child::command("pw-cli")
            .ok()?
            .args(["-m", "load-module", "libpipewire-module-echo-cancel"])
            .arg(monitor_args(mic, sink, &source))
            .env("LC_ALL", "C")
            // It runs until its input ends.
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let loaded = Self {
            loaded: Loaded::Client(client),
            sink: None,
            source,
        };
        loaded.appears().then_some(loaded)
    }

    /// Loads the canceller between `mic` and `sink`, which takes out only what is played into it: the reply. `None` when
    /// the server cannot.
    pub(crate) fn load_for_reply(mic: &str, sink: &str) -> Option<Self> {
        let pid = std::process::id();
        let (ec_sink, ec_source) = (format!("{EC_SINK}{pid}"), format!("{EC_SOURCE}{pid}"));
        let args = [
            "load-module".to_owned(),
            "module-echo-cancel".to_owned(),
            "aec_method=webrtc".to_owned(),
            format!("source_name={ec_source}"),
            format!("sink_name={ec_sink}"),
            format!("source_master={mic}"),
            format!("sink_master={sink}"),
            // No automatic gain: it raises the noise in a pause until it reads as speech.
            "aec_args=webrtc.gain_control=false".to_owned(),
        ];
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let module = pactl(&args)?.trim().to_owned();
        let loaded = Self {
            loaded: Loaded::Module(module),
            sink: Some(ec_sink),
            source: ec_source,
        };
        loaded.appears().then_some(loaded)
    }

    /// Waits until the nodes are there.
    fn appears(&self) -> bool {
        // The nodes appear a moment after the module: capture and playback on a missing name would fall to the default.
        for _ in 0..50 {
            let has = |what: &str, name: &str| {
                pactl(&["list", "short", what])
                    .is_some_and(|out| out.lines().any(|l| l.split('\t').nth(1) == Some(name)))
            };
            if self.sink.as_deref().is_none_or(|sink| has("sinks", sink)) && has("sources", &self.source) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    }
}

/// The arguments of the canceller module that takes what `sink` plays out of `mic`, and gives the rest as `source`.
fn monitor_args(mic: &str, sink: &str, source: &str) -> String {
    let args = serde_json::json!({
        "library.name": "aec/libspa-aec-webrtc",
        "monitor.mode": true,
        // No automatic gain: it raises the noise in a pause until it reads as speech. No noise suppression: behind a
        // canceller that is at work it takes the user's words for noise (over music, 57 of 78 were right with it and 67
        // without, 2026-12-28), and the front end has its own.
        "aec.args": { "webrtc.gain_control": false, "webrtc.noise_suppression": false },
        "capture.props": { "node.name": format!("{source}_mic"), "target.object": mic, "node.passive": true },
        "source.props": { "node.name": source, "node.description": "spidair voice" },
        "sink.props": {
            "node.name": format!("{source}_reference"),
            "target.object": sink,
            "stream.capture.sink": true,
            "node.passive": true,
            // When the device goes, the session looks at the route again: the stream is not moved to another one.
            "node.dont-reconnect": true,
        },
    });
    args.to_string()
}

impl Drop for Canceller {
    fn drop(&mut self) {
        match &mut self.loaded {
            Loaded::Client(client) => {
                let _ = client.kill();
                let _ = client.wait();
            }
            // By its own id: unloading by module name would take every canceller of the machine.
            Loaded::Module(id) => {
                let _ = pactl(&["unload-module", id]);
            }
        }
    }
}

/// The ids of the cancellers in `modules` (`pactl list short modules`) whose helper is gone.
fn stale(modules: &str, alive: impl Fn(u32) -> bool) -> Vec<String> {
    modules
        .lines()
        .filter_map(|line| {
            let (id, rest) = line.split_once('\t')?;
            let at = rest.find(EC_SINK)? + EC_SINK.len();
            let digits: String = rest.get(at..)?.chars().take_while(char::is_ascii_digit).collect();
            let pid = digits.parse::<u32>().ok()?;
            (!alive(pid)).then(|| id.to_owned())
        })
        .collect()
}

/// Unloads the cancellers that helpers which are gone left behind (a kill, a crash).
pub(crate) fn unload_stale() {
    let Some(modules) = pactl(&["list", "short", "modules"]) else {
        return;
    };
    let alive = |pid: u32| cfg!(not(target_os = "linux")) || std::path::Path::new(&format!("/proc/{pid}")).exists();
    for id in stale(&modules, alive) {
        let _ = pactl(&["unload-module", &id]);
    }
}

/// Whether a line of `pactl subscribe` may change the route: a device, a card or the server's default.
pub(crate) fn changes_route(line: &str) -> bool {
    [" on sink #", " on source #", " on server", " on card #"]
        .iter()
        .any(|what| line.contains(what))
}

#[cfg(test)]
mod tests {
    use super::{Kind, Route, Sink, Snapshot, changes_route, resolve, stale};

    fn sink(json: &str) -> Sink {
        serde_json::from_str(json).expect("a sink as pactl writes it")
    }

    /// The operator's line out, and the same card with headphones plugged in.
    fn analog(active: &str) -> Sink {
        sink(&format!(
            r#"{{"name":"alsa_output.analog","description":"Analog Stereo","active_port":"{active}",
                "ports":[{{"name":"analog-output-lineout","type":"Line"}},{{"name":"analog-output-headphones","type":"Headphones"}}],
                "properties":{{"device.icon_name":"audio-card-analog"}}}}"#
        ))
    }

    #[test]
    fn headphones_are_told_from_speakers() {
        assert_eq!(analog("analog-output-lineout").kind(), Kind::Speakers);
        assert_eq!(analog("analog-output-headphones").kind(), Kind::Headphones);
        let bluetooth = sink(r#"{"name":"bluez_output.x","properties":{"device.form_factor":"headset"}}"#);
        assert_eq!(bluetooth.kind(), Kind::Headphones);
        let usb = sink(r#"{"name":"usb","properties":{"device.icon_name":"audio-headphones-usb"}}"#);
        assert_eq!(usb.kind(), Kind::Headphones);
        let speaker = sink(r#"{"name":"bluez_output.y","properties":{"device.form_factor":"speaker"}}"#);
        assert_eq!(speaker.kind(), Kind::Speakers);
        assert_eq!(
            sink(r#"{"name":"virtual","ports":[],"properties":{}}"#).kind(),
            Kind::Unknown
        );
    }

    fn snapshot(default: &str, sinks: Vec<Sink>) -> Snapshot {
        Snapshot {
            sinks,
            sources: vec!["mic".into()],
            default_sink: default.into(),
            default_source: "mic".into(),
        }
    }

    fn named(name: &str, form: &str) -> Sink {
        sink(&format!(
            r#"{{"name":"{name}","description":"The {name}","properties":{{"device.form_factor":"{form}"}}}}"#
        ))
    }

    #[test]
    fn the_default_output_is_followed_to_headphones_and_back() {
        let phones = named("phones", "headphone");
        let speakers = named("speakers", "speaker");
        let both = vec![phones, speakers];
        let on = resolve(&snapshot("phones", both.clone()), None, None, None);
        assert_eq!((on.sink.as_deref(), on.kind), (Some("phones"), Kind::Headphones));
        assert!(on.heard.is_none() && on.is_out_of_hearing(false));
        let off = resolve(&snapshot("speakers", both), None, None, Some(&on));
        assert_eq!((off.sink.as_deref(), off.kind), (Some("speakers"), Kind::Speakers));
        assert!(off.heard.is_some() && !off.is_out_of_hearing(true));
        assert_eq!(off.source.as_deref(), Some("mic"));
    }

    #[test]
    fn a_named_output_that_is_gone_is_waited_for_and_never_swapped() {
        let phones = named("phones", "headphone");
        let speakers = named("speakers", "speaker");
        let here = resolve(
            &snapshot("speakers", vec![phones.clone(), speakers.clone()]),
            Some("phones"),
            None,
            None,
        );
        assert_eq!(here.sink.as_deref(), Some("phones"));
        let gone = resolve(
            &snapshot("speakers", vec![speakers.clone()]),
            Some("phones"),
            None,
            Some(&here),
        );
        assert_eq!(
            (gone.sink.as_deref(), gone.label.as_str()),
            (None, "The phones"),
            "no switch to the default, and the device keeps its name in the message"
        );
        assert!(
            gone.heard.is_none() && !gone.is_out_of_hearing(true),
            "nothing plays: nothing to cancel"
        );
        let again = resolve(
            &snapshot("speakers", vec![speakers.clone()]),
            Some("phones"),
            None,
            Some(&gone),
        );
        assert_eq!(again, gone, "no change while it is gone");
        let back = resolve(
            &snapshot("speakers", vec![phones, speakers]),
            Some("phones"),
            None,
            Some(&gone),
        );
        assert_eq!(back.sink.as_deref(), Some("phones"));
    }

    /// The mic hears the podcast on the speakers, also when the voice speaks on headphones.
    #[test]
    fn what_the_mic_hears_is_the_reply_or_else_what_the_others_play() {
        let phones = named("phones", "headphone");
        let speakers = named("speakers", "speaker");
        let tv = named("tv", "tv");
        let all = vec![phones, speakers, tv];
        let route = |output, default| resolve(&snapshot(default, all.clone()), output, None, None);
        let reference = |route: &Route| [true, false].map(|all| route.reference(all).map(str::to_owned));
        let (speaker, tv) = (Some("speakers".to_owned()), Some("tv".to_owned()));
        assert_eq!(reference(&route(None, "speakers")), [speaker.clone(), speaker.clone()]);
        assert_eq!(reference(&route(Some("phones"), "speakers")), [speaker, None]);
        assert_eq!(reference(&route(Some("tv"), "speakers")), [tv.clone(), tv]);
        assert_eq!(reference(&route(None, "phones")), [None, None]);
        assert_eq!(route(Some("phones"), "spidair_voice_ec_sink_1").heard, None);
        assert_ne!(
            route(Some("phones"), "speakers"),
            route(Some("phones"), "tv"),
            "the default is followed"
        );
    }

    #[test]
    fn the_canceller_listens_to_the_sink_and_takes_no_stream() {
        let args: serde_json::Value = serde_json::from_str(&super::monitor_args("a \"mic\"", "desk", "ours")).unwrap();
        assert_eq!(args["monitor.mode"], true);
        assert_eq!(args["capture.props"]["target.object"], "a \"mic\"");
        assert_eq!(args["aec.args"]["webrtc.noise_suppression"], false);
        assert_eq!(args["source.props"]["node.name"], "ours");
        assert_eq!(args["sink.props"]["target.object"], "desk");
        assert_eq!(args["sink.props"]["stream.capture.sink"], true);
    }

    #[test]
    fn our_own_nodes_as_the_default_change_nothing() {
        let speakers = named("speakers", "speaker");
        let previous = Route {
            sink: Some("speakers".into()),
            label: "The speakers".into(),
            kind: Kind::Speakers,
            source: Some("mic".into()),
            heard: Some("speakers".into()),
        };
        let mut snap = snapshot("spidair_voice_ec_sink_12", vec![speakers]);
        snap.default_source = "spidair_voice_ec_source_12".into();
        assert_eq!(resolve(&snap, None, None, Some(&previous)), previous);
    }

    #[test]
    fn an_unknown_sink_is_cancelled_and_the_setting_only_speaks_for_it_without_a_canceller() {
        let route = resolve(&snapshot("v", vec![sink(r#"{"name":"v"}"#)]), None, None, None);
        assert!(route.heard.is_some());
        assert!(!route.is_out_of_hearing(false));
        assert!(route.is_out_of_hearing(true));
    }

    #[test]
    fn only_cancellers_of_helpers_that_are_gone_are_unloaded() {
        let modules = "30\tlibpipewire-module-echo-cancel\t{\n\
            7\tmodule-echo-cancel\taec_method=webrtc source_name=spidair_voice_ec_source_100 sink_name=spidair_voice_ec_sink_100\n\
            8\tmodule-echo-cancel\taec_method=webrtc source_name=spidair_voice_ec_source_200 sink_name=spidair_voice_ec_sink_200\n\
            9\tmodule-null-sink\tsink_name=sink-sunshine-stereo\n";
        assert_eq!(stale(modules, |pid| pid == 200), vec!["7".to_owned()]);
    }

    #[test]
    fn device_events_are_told_from_stream_events() {
        assert!(changes_route("Event 'change' on server"));
        assert!(changes_route("Event 'remove' on sink #41"));
        assert!(changes_route("Event 'change' on card #3"));
        assert!(!changes_route("Event 'new' on sink-input #12"));
        assert!(!changes_route("Event 'new' on client #5"));
    }
}
