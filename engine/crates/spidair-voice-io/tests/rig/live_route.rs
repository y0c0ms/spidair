//! The live session's route (operator, 2026-12-22), through the helper binary with `pactl`, `parec` and `paplay` stood in
//! by shell scripts: speakers get the echo canceller, headphones none, the default output is followed, a named output
//! that goes away is waited for, and the canceller is unloaded at the end. No device is opened. Unix only: the stand-ins
//! are shell scripts.

#![cfg(unix)]

use super::fixtures::concat;
use super::p3::{quiet, voice};
use super::{Rig, WAIT, open_cmd};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// `pactl` over files: the sinks and the default the test writes, the module it loads, and the events the test appends.
const PACTL: &str = r#"#!/bin/sh
pw_runs() { pid=$(cat "$FAKE/pw-cli.pid" 2>/dev/null); [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; }
if [ -f "$FAKE/server_down" ] || [ -f "$FAKE/no_pactl" ]; then echo "$*" >> "$FAKE/asked"; exit 1; fi
case "$*" in
  "-f json list sinks") cat "$FAKE/sinks.json" ;;
  "list short sources") printf '1\tmic\n'; if [ -f "$FAKE/ec_source" ]; then printf '2\t%s\n' "$(cat "$FAKE/ec_source")"; fi
    if pw_runs; then printf '4\t%s\n' "$(cat "$FAKE/pw_source")"; fi ;;
  "list short sinks") if [ -f "$FAKE/ec_sink" ]; then printf '3\t%s\n' "$(cat "$FAKE/ec_sink")"; fi ;;
  "list short modules") printf '9\tmodule-echo-cancel\tsink_name=spidair_voice_ec_sink_999999999\n' ;;
  get-default-sink) cat "$FAKE/default_sink" ;;
  get-default-source) echo mic ;;
  load-module*)
    if [ -f "$FAKE/no_ec" ]; then exit 1; fi
    for a in "$@"; do
      case "$a" in
        source_name=*) echo "${a#source_name=}" > "$FAKE/ec_source" ;;
        sink_name=*) echo "${a#sink_name=}" > "$FAKE/ec_sink" ;;
      esac
    done
    echo "$*" >> "$FAKE/log"; echo 77 ;;
  unload-module*) if [ "$2" = 77 ]; then rm -f "$FAKE/ec_sink" "$FAKE/ec_source"; fi; echo "$*" >> "$FAKE/log" ;;
  subscribe) echo $$ > "$FAKE/pactl.pid"; exec tail -n +1 -f "$FAKE/events" ;;
esac
"#;

/// `pw-cli` with the canceller it loads, for as long as it runs.
const PW_CLI: &str = r#"#!/bin/sh
echo "pw-cli $*" >> "$FAKE/log"
if [ -f "$FAKE/server_down" ] || [ -f "$FAKE/no_ec" ] || [ -f "$FAKE/no_pw" ]; then exit 1; fi
printf '%s\n' "$*" | grep -o 'spidair_voice_ec_source_[0-9]*' | head -n 1 > "$FAKE/pw_source"
echo $$ > "$FAKE/pw-cli.pid"
exec cat > /dev/null
"#;

/// A capture that writes what the room says (`mic.raw`), then silence, at about the pace of a mic. It ends while the
/// server is down.
const PAREC: &str = r#"#!/bin/sh
pw_runs() { pid=$(cat "$FAKE/pw-cli.pid" 2>/dev/null); [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; }
echo "parec $*" >> "$FAKE/log"
if [ -f "$FAKE/server_down" ]; then exit 1; fi
# What is recorded beside the mic is silent, and not the one the tests stop.
case "$*" in
  *.monitor) exec sleep 1000 ;;
  *--device=mic) if pw_runs; then exec sleep 1000; fi ;;
esac
echo $$ > "$FAKE/parec.pid"
if [ -f "$FAKE/echo" ]; then
  # The room: what the speaker plays now comes back while `loud` is there, and the user talks once `talk` is. The echo
  # canceller's source holds only the user. It is the last frame played, not the next unread one: read in turn, a busy
  # machine's echo fell further and further behind the reply, which no room does.
  case "$*" in *spidair_voice_ec_source*) cancelled=1 ;; *) cancelled= ;; esac
  exec 4< "$FAKE/mic.raw"
  while :; do
    if [ -f "$FAKE/talk" ]; then head -c 1024 <&4 > "$FAKE/frame"
    elif [ -n "$cancelled" ] || [ ! -f "$FAKE/loud" ]; then : > "$FAKE/frame"
    else tail -c 1024 "$FAKE/played" > "$FAKE/frame"; fi
    if [ -s "$FAKE/frame" ]; then cat "$FAKE/frame" || exit 0; else head -c 1024 /dev/zero || exit 0; fi
    sleep 0.03
  done
fi
exec 3< "$FAKE/mic.raw"
while :; do
  head -c 1024 <&3 > "$FAKE/frame"
  if [ -s "$FAKE/frame" ]; then cat "$FAKE/frame" || exit 0; else head -c 1024 /dev/zero || exit 0; fi
  sleep 0.03
done
"#;

/// A playback that takes what it is given; it fails at once while the test asks it to.
const PAPLAY: &str = r#"#!/bin/sh
echo "paplay $*" >> "$FAKE/log"
if [ -f "$FAKE/paplay_fails" ] || [ -f "$FAKE/server_down" ]; then exit 1; fi
echo $$ > "$FAKE/paplay.pid"
if [ -f "$FAKE/echo" ]; then exec cat >> "$FAKE/played"; fi
exec cat > /dev/null
"#;

const SPEAKERS: &str =
    r#"{"name":"speakers","description":"Desk Speakers","properties":{"device.form_factor":"speaker"}}"#;
const PHONES: &str = r#"{"name":"phones","description":"Head Set","properties":{"device.form_factor":"headset"}}"#;

pub(super) struct Fake {
    dir: tempfile::TempDir,
}

impl Fake {
    pub(super) fn new(sinks: &[&str], default: &str) -> Self {
        let dir = tempfile::tempdir().expect("a temp folder");
        for (name, script) in [
            ("pactl", PACTL),
            ("pw-cli", PW_CLI),
            ("parec", PAREC),
            ("paplay", PAPLAY),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, script).expect("write a stand-in");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("make it runnable");
        }
        let fake = Self { dir };
        fake.sinks(sinks, default);
        fake.write("events", "");
        fake.write("mic.raw", "");
        fake
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    pub(super) fn file(&self, name: &str) -> PathBuf {
        self.path().join(name)
    }

    pub(super) fn write(&self, name: &str, text: &str) {
        std::fs::write(self.file(name), text).expect("write a stand-in's file");
    }

    pub(super) fn sinks(&self, sinks: &[&str], default: &str) {
        self.write("sinks.json", &format!("[{}]", sinks.join(",")));
        self.write("default_sink", default);
    }

    /// The server says a device changed.
    pub(super) fn changed(&self) {
        let mut events = std::fs::OpenOptions::new()
            .append(true)
            .open(self.file("events"))
            .expect("the events file");
        writeln!(events, "Event 'change' on server").expect("append an event");
    }

    /// What the room says from now on.
    pub(super) fn room(&self, parts: &[Vec<i16>]) {
        let bytes: Vec<u8> = concat(parts).iter().flat_map(|s| s.to_le_bytes()).collect();
        std::fs::write(self.file("mic.raw"), bytes).expect("write what the mic hears");
    }

    /// The process id a stand-in wrote when it started.
    fn pid_of(&self, tool: &str) -> String {
        let deadline = Instant::now() + WAIT;
        loop {
            match std::fs::read_to_string(self.file(tool)) {
                Ok(pid) if pid.ends_with('\n') => return pid,
                _ => assert!(Instant::now() < deadline, "{tool}: the tool runs"),
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn kill(&self, tool: &str) {
        let pid = self.pid_of(tool);
        let killed = std::process::Command::new("kill").args(["-9", pid.trim()]).status();
        assert!(killed.is_ok_and(|s| s.success()), "{tool} is stopped");
        // The next one writes its own.
        std::fs::remove_file(self.file(tool)).expect("it was there");
    }

    /// The sound server goes away, and its clients with it.
    fn server_stops(&self) {
        // All three run first: one that is still starting would see the server down and never write its pid.
        let tools = ["parec.pid", "paplay.pid", "pactl.pid"];
        for tool in tools {
            self.pid_of(tool);
        }
        self.write("server_down", "");
        for tool in tools {
            self.kill(tool);
        }
    }

    fn server_starts(&self) {
        std::fs::remove_file(self.file("server_down")).expect("the server was down");
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.file("log")).unwrap_or_default()
    }

    pub(super) fn helper(&self) -> Rig {
        let path = format!("{}:/usr/bin:/bin", self.path().display());
        Rig::start_with_env(
            self.path(),
            &[("PATH", path), ("FAKE", self.path().display().to_string())],
        )
    }
}

/// The next event of kind `ev` that `wanted` accepts.
pub(super) fn wait(rig: &mut Rig, ev: &str, wanted: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + WAIT;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Some(event) = rig.wait_for(ev, left) else { break };
        if wanted(&event) {
            return event;
        }
    }
    panic!("no such {ev} event in time");
}

pub(super) fn output_notice(rig: &mut Rig, detail: &str) {
    wait(rig, "notice", |v| {
        v["kind"] == json!("output") && v["detail"] == json!(detail)
    });
}

/// A speech service that answers every sentence with a tone as long as its text needs.
fn speech_service() -> String {
    speech_service_with(|_, samples| vec![0x1010; samples])
}

/// A speech service that answers a sentence with the audio `voice` makes of its text and its length in samples.
pub(super) fn speech_service_with(voice: fn(&str, usize) -> Vec<i16>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a port");
    let port = listener.local_addr().expect("the local address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            std::thread::spawn(move || answer(stream, voice));
        }
    });
    format!("http://127.0.0.1:{port}")
}

fn answer(mut stream: TcpStream, voice: fn(&str, usize) -> Vec<i16>) {
    let mut request = Vec::new();
    let mut chunk = [0u8; 4096];
    let body = loop {
        let Ok(n) = stream.read(&mut chunk) else { return };
        if n == 0 {
            return;
        }
        request.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&request);
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("Content-Length: "))
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            if body.len() >= length {
                break (head.to_owned(), body.to_owned());
            }
        }
    };
    let (head, body) = body;
    if !head.starts_with("POST /v1/audio/speech") {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    }
    let text = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| v["input"].as_str().map(str::to_owned))
        .unwrap_or_default();
    // 60 ms of 24 kHz audio a character.
    let pcm = super::fixtures::pcm_bytes(&voice(&text, text.chars().count().max(1) * 1440));
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        pcm.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&pcm);
}

fn speak(rig: &mut Rig, generation: u64) {
    rig.send(&json!({"cmd": "speak", "gen": generation, "text": "Checking.", "voice": "v", "speed": 1.0}));
    wait(rig, "played", |v| v["gen"] == json!(generation));
}

/// The canceller listens to all that the speakers play, and nothing is moved: speech goes to the device itself.
#[test]
fn speakers_get_a_canceller_for_what_every_program_plays() {
    let fake = Fake::new(&[SPEAKERS, PHONES], "speakers");
    let mut rig = fake.helper();
    rig.send(&open_cmd(&json!({"tts_url": speech_service()})));
    output_notice(&mut rig, "Desk Speakers: speakers, echo canceller on");
    speak(&mut rig, 1);
    let log = fake.log();
    let has = |start: &str, part: &str| log.lines().any(|l| l.starts_with(start) && l.contains(part));
    assert!(
        has("pw-cli -m load-module libpipewire-module-echo-cancel", "monitor.mode"),
        "{log}"
    );
    assert!(has("parec ", "--device=spidair_voice_ec_source_"), "{log}");
    assert!(
        has("parec ", "--device=speakers.monitor") && has("parec ", "--device=mic"),
        "{log}"
    );
    assert!(
        has("paplay ", "--device=speakers") && !log.contains("\nload-module"),
        "{log}"
    );
    let canceller = fake.pid_of("pw-cli.pid");
    let runs = || Path::new(&format!("/proc/{}", canceller.trim())).exists();
    assert!(runs());
    // Speech goes to the headphones, and the others go on playing on the speakers: they are still taken out.
    rig.send(&configure(
        &json!({"tts_url": speech_service(), "device_out": "phones"}),
    ));
    output_notice(&mut rig, "Head Set: headphones, echo canceller on");
    assert!(!runs(), "the one before is gone");
    speak(&mut rig, 2);
    fake.sinks(&[SPEAKERS, PHONES], "phones");
    fake.changed();
    output_notice(&mut rig, "Head Set: headphones, echo canceller off");
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// Without `pw-cli` the reply is still taken out.
#[test]
fn without_pw_cli_the_canceller_is_the_servers_own() {
    let fake = Fake::new(&[SPEAKERS], "speakers");
    fake.write("no_pw", "");
    let mut rig = fake.helper();
    rig.send(&open_cmd(&json!({})));
    output_notice(&mut rig, "Desk Speakers: speakers, echo canceller on");
    assert!(
        fake.log().contains("source_master=mic sink_master=speakers"),
        "{}",
        fake.log()
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// The settings of an open session.
fn configure(settings: &Value) -> Value {
    let mut command = open_cmd(settings);
    command["cmd"] = json!("configure");
    command
}

#[test]
fn the_default_output_is_followed_and_speakers_get_the_canceller() {
    let fake = Fake::new(&[SPEAKERS, PHONES], "speakers");
    let mut rig = fake.helper();
    rig.send(&open_cmd(
        &json!({"tts_url": speech_service(), "ignore_other_audio": false}),
    ));
    output_notice(&mut rig, "Desk Speakers: speakers, echo canceller on");
    let log = fake.log();
    assert!(
        log.contains("unload-module 9") && log.contains("source_master=mic sink_master=speakers"),
        "a stale canceller is unloaded and one is loaded between the mic and the speakers:\n{log}"
    );
    rig.send(&json!({"cmd": "prepare", "texts": ["Checking.", "On it."], "voice": "v", "speed": 1.0}));
    speak(&mut rig, 1);
    let so_far = rig.drain(std::time::Duration::from_millis(300));
    assert!(
        !so_far.iter().any(|v| v["kind"] == json!("mic_back")),
        "nothing had failed: {so_far:?}"
    );
    // The reply came through the canceller: it is not trusted any more.
    rig.send(&json!({"cmd": "distrust_canceller"}));
    wait(&mut rig, "notice", |v| v["kind"] == json!("half_duplex"));
    fake.sinks(&[SPEAKERS, PHONES], "phones");
    fake.changed();
    output_notice(&mut rig, "Head Set: headphones, echo canceller off");
    assert!(fake.log().contains("unload-module 77"), "{}", fake.log());
    speak(&mut rig, 2);
    fake.sinks(&[SPEAKERS, PHONES], "speakers");
    fake.changed();
    output_notice(&mut rig, "Desk Speakers: speakers, echo canceller on");
    assert!(rig.finish(WAIT), "the helper did not exit after close");
    assert!(
        !fake.file("ec_sink").exists(),
        "the canceller is unloaded at the end:\n{}",
        fake.log()
    );
}

#[test]
fn a_named_output_that_goes_is_waited_for_and_the_speech_goes_on_there() {
    let fake = Fake::new(&[SPEAKERS, PHONES], "speakers");
    let mut rig = fake.helper();
    rig.send(&open_cmd(&json!({"tts_url": speech_service(), "device_out": "phones"})));
    output_notice(&mut rig, "Head Set: headphones, echo canceller on");
    fake.sinks(&[SPEAKERS], "speakers");
    fake.changed();
    wait(&mut rig, "device", |v| {
        v["event"] == json!("output_lost") && v["name"] == json!("Head Set")
    });
    let before = fake.log().matches("paplay ").count();
    rig.send(&json!({"cmd": "speak", "gen": 1, "text": "Checking.", "voice": "v", "speed": 1.0}));
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(
        fake.log().matches("paplay ").count(),
        before,
        "nothing plays elsewhere:\n{}",
        fake.log()
    );
    fake.sinks(&[SPEAKERS, PHONES], "speakers");
    fake.changed();
    wait(&mut rig, "device", |v| v["event"] == json!("output_restored"));
    wait(&mut rig, "played", |v| {
        v["gen"] == json!(1) && v["reason"] == json!("done")
    });
    let log = fake.log();
    assert!(
        log.lines()
            .filter(|l| l.starts_with("paplay "))
            .all(|l| l.contains("--device=phones") && l.contains("node.dont-reconnect")),
        "only the named device, and never moved:\n{log}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn a_playback_that_keeps_failing_is_reported() {
    let fake = Fake::new(&[SPEAKERS], "speakers");
    fake.write("paplay_fails", "");
    let mut rig = fake.helper();
    rig.send(&open_cmd(&json!({})));
    wait(&mut rig, "error", |v| v["kind"] == json!("no_output"));
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// The panel said "mic open" and nothing was heard until the headset was back.
#[test]
fn the_mic_is_heard_while_the_named_output_is_off_from_the_start() {
    let fake = Fake::new(&[SPEAKERS], "speakers");
    fake.room(&[quiet(500), voice(1500, 21), quiet(2000)]);
    let mut rig = fake.helper();
    rig.send(&open_cmd(&json!({"device_out": "phones"})));
    wait(&mut rig, "device", |v| v["event"] == json!("output_lost"));
    wait(&mut rig, "speech_start", |_| true);
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// A restart of the sound server ends `parec`, `paplay` and `pactl` together: voice stayed deaf and silent.
#[test]
fn after_a_restart_of_the_sound_server_it_hears_speaks_and_follows_the_devices_again() {
    let fake = Fake::new(&[SPEAKERS, PHONES], "phones");
    fake.room(&[quiet(300), voice(20_000, 22)]);
    let mut rig = fake.helper();
    rig.send(&open_cmd(&json!({"tts_url": speech_service()})));
    output_notice(&mut rig, "Head Set: headphones, echo canceller off");
    wait(&mut rig, "speech_start", |_| true);
    fake.server_stops();
    wait(&mut rig, "speech_end", |_| true);
    wait(&mut rig, "error", |v| v["kind"] == json!("source_stalled"));
    rig.send(&json!({"cmd": "speak", "gen": 1, "text": "Checking.", "voice": "v", "speed": 1.0}));
    std::thread::sleep(std::time::Duration::from_secs(2));
    let asked = std::fs::read_to_string(fake.file("asked")).unwrap_or_default();
    assert!(
        asked.lines().count() < 8,
        "asked now and then, not all the time:\n{asked}"
    );
    fake.server_starts();
    wait(&mut rig, "notice", |v| v["kind"] == json!("mic_back"));
    wait(&mut rig, "speech_start", |_| true);
    let played = wait(&mut rig, "played", |v| v["gen"] == json!(1));
    assert_eq!(played["reason"], json!("done"), "the sentence waited for the speaker");
    // The default changed while nobody listened, or changes now: it is followed again.
    let watched = Instant::now() + WAIT;
    while !std::fs::read_to_string(fake.file("pactl.pid"))
        .is_ok_and(|p| Path::new(&format!("/proc/{}", p.trim())).exists())
    {
        assert!(Instant::now() < watched, "the device events are followed again");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    fake.sinks(&[SPEAKERS, PHONES], "speakers");
    fake.changed();
    output_notice(&mut rig, "Desk Speakers: speakers, echo canceller on");
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// Voice stayed on, deaf and with replies that never played.
#[test]
fn a_mic_that_does_not_come_back_ends_voice() {
    let fake = Fake::new(&[SPEAKERS], "speakers");
    let mut rig = fake.helper();
    rig.send(&open_cmd(&json!({})));
    output_notice(&mut rig, "Desk Speakers: speakers, echo canceller on");
    fake.server_stops();
    wait(&mut rig, "error", |v| v["kind"] == json!("source_stalled"));
    wait(&mut rig, "error", |v| v["kind"] == json!("no_input"));
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// Without `pactl` nothing tells of the devices: a tool that stops is started again on the device the settings name.
#[test]
fn without_pactl_a_mic_and_a_speaker_that_stop_are_opened_again() {
    let fake = Fake::new(&[], "");
    fake.write("no_pactl", "");
    let mut rig = fake.helper();
    rig.send(&open_cmd(
        &json!({"tts_url": speech_service(), "device_in": "desk-mic", "device_out": "desk-speaker"}),
    ));
    wait(&mut rig, "ready", |_| true);
    speak(&mut rig, 1);
    fake.kill("paplay.pid");
    fake.pid_of("paplay.pid");
    rig.send(&json!({"cmd": "speak", "gen": 2, "text": "Checking.", "voice": "v", "speed": 1.0}));
    let played = wait(&mut rig, "played", |v| v["gen"] == json!(2));
    assert_eq!(played["reason"], json!("done"), "the first stop is repaired");
    fake.kill("parec.pid");
    wait(&mut rig, "error", |v| v["kind"] == json!("source_stalled"));
    fake.room(&[quiet(300), voice(1500, 23), quiet(1000)]);
    wait(&mut rig, "notice", |v| v["kind"] == json!("mic_back"));
    wait(&mut rig, "speech_start", |_| true);
    let log = fake.log();
    let opened = |tool: &str, device: &str| {
        let lines: Vec<&str> = log.lines().filter(|l| l.starts_with(tool)).collect();
        assert!(lines.iter().all(|l| l.contains(device)), "{log}");
        lines.len()
    };
    assert_eq!(opened("parec ", "--device=desk-mic"), 2);
    assert_eq!(
        opened("paplay ", "--device=desk-speaker"),
        3,
        "once for its own stop, once with the mic"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}
