//! The live session's route (operator, 2026-12-22), through the helper binary with `pactl`, `parec` and `paplay` stood in
//! by shell scripts: speakers get the echo canceller, headphones none, the default output is followed, a named output
//! that goes away is waited for, and the canceller is unloaded at the end. No device is opened. Unix only: the stand-ins
//! are shell scripts.

#![cfg(unix)]

use super::{Rig, WAIT, open_cmd};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// `pactl` over files: the sinks and the default the test writes, the module it loads, and the events the test appends.
const PACTL: &str = r#"#!/bin/sh
case "$*" in
  "-f json list sinks") cat "$FAKE/sinks.json" ;;
  "list short sources") printf '1\tmic\n'; if [ -f "$FAKE/ec_source" ]; then printf '2\t%s\n' "$(cat "$FAKE/ec_source")"; fi ;;
  "list short sinks") if [ -f "$FAKE/ec_sink" ]; then printf '3\t%s\n' "$(cat "$FAKE/ec_sink")"; fi ;;
  "list short modules") printf '9\tmodule-echo-cancel\tsink_name=spidair_voice_ec_sink_999999999\n' ;;
  get-default-sink) cat "$FAKE/default_sink" ;;
  get-default-source) echo mic ;;
  load-module*)
    for a in "$@"; do
      case "$a" in
        source_name=*) echo "${a#source_name=}" > "$FAKE/ec_source" ;;
        sink_name=*) echo "${a#sink_name=}" > "$FAKE/ec_sink" ;;
      esac
    done
    echo "$*" >> "$FAKE/log"; echo 77 ;;
  unload-module*) if [ "$2" = 77 ]; then rm -f "$FAKE/ec_sink" "$FAKE/ec_source"; fi; echo "$*" >> "$FAKE/log" ;;
  subscribe) exec tail -n +1 -f "$FAKE/events" ;;
esac
"#;

/// A capture that writes silence at about the pace of a mic.
const PAREC: &str = r#"#!/bin/sh
echo "parec $*" >> "$FAKE/log"
while :; do head -c 1024 /dev/zero || exit 0; sleep 0.03; done
"#;

/// A playback that takes what it is given; it fails at once while the test asks it to.
const PAPLAY: &str = r#"#!/bin/sh
echo "paplay $*" >> "$FAKE/log"
if [ -f "$FAKE/paplay_fails" ]; then exit 1; fi
exec cat > /dev/null
"#;

const SPEAKERS: &str =
    r#"{"name":"speakers","description":"Desk Speakers","properties":{"device.form_factor":"speaker"}}"#;
const PHONES: &str = r#"{"name":"phones","description":"Head Set","properties":{"device.form_factor":"headset"}}"#;

struct Fake {
    dir: tempfile::TempDir,
}

impl Fake {
    fn new(sinks: &[&str], default: &str) -> Self {
        let dir = tempfile::tempdir().expect("a temp folder");
        for (name, script) in [("pactl", PACTL), ("parec", PAREC), ("paplay", PAPLAY)] {
            let path = dir.path().join(name);
            std::fs::write(&path, script).expect("write a stand-in");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("make it runnable");
        }
        let fake = Self { dir };
        fake.sinks(sinks, default);
        fake.write("events", "");
        fake
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.file(name), text).expect("write a stand-in's file");
    }

    fn sinks(&self, sinks: &[&str], default: &str) {
        self.write("sinks.json", &format!("[{}]", sinks.join(",")));
        self.write("default_sink", default);
    }

    /// The server says a device changed.
    fn changed(&self) {
        let mut events = std::fs::OpenOptions::new()
            .append(true)
            .open(self.file("events"))
            .expect("the events file");
        writeln!(events, "Event 'change' on server").expect("append an event");
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.file("log")).unwrap_or_default()
    }

    fn helper(&self) -> Rig {
        let path = format!("{}:/usr/bin:/bin", self.path().display());
        Rig::start_with_env(
            self.path(),
            &[("PATH", path), ("FAKE", self.path().display().to_string())],
        )
    }
}

/// The next event of kind `ev` that `wanted` accepts.
fn wait(rig: &mut Rig, ev: &str, wanted: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + WAIT;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Some(event) = rig.wait_for(ev, left) else { break };
        if wanted(&event) {
            return event;
        }
    }
    panic!("no such {ev} event in time");
}

fn output_notice(rig: &mut Rig, detail: &str) {
    wait(rig, "notice", |v| {
        v["kind"] == json!("output") && v["detail"] == json!(detail)
    });
}

/// A speech service that answers every sentence with a tone as long as its text needs.
fn speech_service() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a port");
    let port = listener.local_addr().expect("the local address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            std::thread::spawn(move || answer(stream));
        }
    });
    format!("http://127.0.0.1:{port}")
}

fn answer(mut stream: TcpStream) {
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
    let chars = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| v["input"].as_str().map(|t| t.chars().count()))
        .unwrap_or(10);
    // 60 ms of 24 kHz audio a character.
    let pcm = vec![0x10u8; chars * 1440 * 2];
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

#[test]
fn the_default_output_is_followed_and_speakers_get_the_canceller() {
    let fake = Fake::new(&[SPEAKERS, PHONES], "speakers");
    let mut rig = fake.helper();
    rig.send(&open_cmd(&json!({"tts_url": speech_service()})));
    output_notice(&mut rig, "Desk Speakers: speakers, echo canceller on");
    let log = fake.log();
    assert!(
        log.contains("unload-module 9") && log.contains("source_master=mic sink_master=speakers"),
        "a stale canceller is unloaded and one is loaded between the mic and the speakers:\n{log}"
    );
    rig.send(&json!({"cmd": "prepare", "texts": ["Checking.", "On it."], "voice": "v", "speed": 1.0}));
    speak(&mut rig, 1);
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
    output_notice(&mut rig, "Head Set: headphones, echo canceller off");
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
