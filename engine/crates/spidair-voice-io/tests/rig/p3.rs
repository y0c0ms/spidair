//! P3 red proof tests through the helper binary (rig mode): the capture front, the endpointing, the speech-to-text
//! requests, and the races of voice mode (VM-10, VM-12, VM-15, VM-20, VM-21, VM-22, VM-25, F5, F13, F16's race
//! partner). Each test names the requirement it proves. The fake endpoint records every request it reads.
//!
//! Protocol assumed here, beyond design 4.2 (P3 defines it; the proof tests state it): a `transcript` event with
//! `kind` (`partial` or `final`) and `text`; an `error` of kind `stt_down` after a refused request; a `notice` or
//! `error` of kind `vocab_prompt_inert` whose `detail` names the server setting (`-mc`). Utterance requests are those sent
//! after the first `speech_start`: the clips open with a second of silence, so the startup check is before it.
//!
//! The tests run in real time (the mic clock paces the clip), so each takes the length of its clip.

use super::fixtures::{RATE, concat, samples_for, speech_like, write_wav};
use super::{Rig, hold_ptt, open_cmd};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One request the fake endpoint read in full.
#[derive(Debug, Clone)]
pub(super) struct Seen {
    at: Instant,
    host: String,
    path: String,
    pub(super) body: Vec<u8>,
}

/// How the fake endpoint answers one request.
#[derive(Debug, Clone)]
pub(super) struct Reply {
    pub(super) status: u16,
    pub(super) text: String,
    pub(super) delay: Duration,
}

/// Chooses the reply from the request and its index in arrival order.
pub(super) type Policy = Arc<dyn Fn(&Seen, usize) -> Reply + Send + Sync>;

/// A fake HTTP endpoint on 127.0.0.1 that records the requests it reads.
#[derive(Clone)]
pub(super) struct Fake {
    pub(super) url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Fake {
    pub(super) fn start(policy: Policy) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("bind a port: {e}"));
        let addr = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("the local address: {e}"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let policy = Arc::clone(&policy);
                let log = Arc::clone(&log);
                std::thread::spawn(move || serve(stream, &policy, &log));
            }
        });
        Self {
            url: format!("http://{addr}"),
            seen,
        }
    }

    pub(super) fn requests(&self) -> Vec<Seen> {
        self.seen.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub(super) fn count(&self) -> usize {
        self.requests().len()
    }

    /// The host:port the URL names (the Host header of a request to it).
    fn authority(&self) -> &str {
        self.url.trim_start_matches("http://")
    }
}

/// A policy that answers every request with `text` at once.
pub(super) fn fixed(text: &str) -> Policy {
    let text = text.to_owned();
    Arc::new(move |_: &Seen, _: usize| Reply {
        status: 200,
        text: text.clone(),
        delay: Duration::ZERO,
    })
}

/// Reads one request (headers and a Content-Length body); None when the peer sent nothing (a bare connect).
fn read_request(stream: &mut TcpStream) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        if let Some(split) = find(&data, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..split]).to_ascii_lowercase();
            let want = head
                .lines()
                .find_map(|l| {
                    l.strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            if data.len() >= split + 4 + want {
                break;
            }
        }
    }
    (!data.is_empty()).then_some(data)
}

fn serve(mut stream: TcpStream, policy: &Policy, log: &Mutex<Vec<Seen>>) {
    let Some(raw) = read_request(&mut stream) else {
        return;
    };
    let split = find(&raw, b"\r\n\r\n").unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let path = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("")
        .to_owned();
    let host = head
        .lines()
        .find_map(|l| l.strip_prefix("Host: "))
        .unwrap_or("")
        .to_owned();
    let body = raw.get(split + 4..).unwrap_or(&[]).to_vec();
    let seen = Seen {
        at: Instant::now(),
        host,
        path,
        body,
    };
    let index = match log.lock() {
        Ok(mut guard) => {
            guard.push(seen.clone());
            guard.len() - 1
        }
        Err(_) => 0,
    };
    let reply = policy(&seen, index);
    std::thread::sleep(reply.delay);
    // A text that is a JSON object is the whole answer.
    let payload = if reply.text.starts_with('{') {
        reply.text
    } else {
        json!({ "text": reply.text }).to_string()
    };
    let response = format!(
        "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        reply.status,
        payload.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

/// The first position of `needle` in `hay`.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The value of a multipart form field (`name="<name>"`), when present.
fn form_field(body: &[u8], name: &str) -> Option<String> {
    let key = format!("name=\"{name}\"\r\n\r\n");
    let at = find(body, key.as_bytes())? + key.len();
    let rest = &body[at..];
    let end = find(rest, b"\r\n").unwrap_or(rest.len());
    Some(String::from_utf8_lossy(&rest[..end]).into_owned())
}

/// Whether the body carries a WAV of 16 kHz mono 16-bit PCM (VM-20).
fn wav_is_16k_mono(body: &[u8]) -> bool {
    let Some(at) = find(body, b"RIFF") else {
        return false;
    };
    let wav = &body[at..];
    wav.len() >= 28
        && &wav[8..12] == b"WAVE"
        && &wav[12..16] == b"fmt "
        && u16::from_le_bytes([wav[20], wav[21]]) == 1
        && u16::from_le_bytes([wav[22], wav[23]]) == 1
        && u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]) == RATE
}

/// The helper's events with the time each batch arrived.
pub(super) type Stamped = (Instant, Value);

/// Reads the helper's events for up to `budget`, stopping early once `done` holds for the events so far.
pub(super) fn pump(rig: &mut Rig, budget: Duration, done: impl Fn(&[Stamped]) -> bool) -> Vec<Stamped> {
    let deadline = Instant::now() + budget;
    let mut events: Vec<Stamped> = Vec::new();
    while Instant::now() < deadline {
        let now = Instant::now();
        events.extend(rig.drain(Duration::from_millis(100)).into_iter().map(|v| (now, v)));
        if done(&events) {
            break;
        }
    }
    events
}

pub(super) fn count_ev(events: &[Stamped], ev: &str) -> usize {
    events.iter().filter(|(_, v)| v["ev"] == ev).count()
}

pub(super) fn has_error(events: &[Stamped], kind: &str) -> bool {
    events.iter().any(|(_, v)| v["ev"] == "error" && v["kind"] == kind)
}

pub(super) fn finals(events: &[Stamped]) -> Vec<Value> {
    events
        .iter()
        .filter(|(_, v)| v["ev"] == "transcript" && v["kind"] == "final")
        .map(|(_, v)| v.clone())
        .collect()
}

pub(super) fn first_speech_start(events: &[Stamped]) -> Option<Instant> {
    events
        .iter()
        .find(|(_, v)| v["ev"] == "speech_start")
        .map(|(at, _)| *at)
}

/// The requests the endpoint read after the first speech start: the utterance requests (not the startup check).
pub(super) fn utterance_requests(fake: &Fake, since: Option<Instant>) -> Vec<Seen> {
    let Some(since) = since else {
        return Vec::new();
    };
    fake.requests().into_iter().filter(|s| s.at >= since).collect()
}

pub(super) fn voice(ms: u32, seed: u64) -> Vec<i16> {
    speech_like(ms, seed)
}

pub(super) fn quiet(ms: u32) -> Vec<i16> {
    vec![0; samples_for(RATE, ms)]
}

/// Writes the parts as one WAV in `dir`; returns its path for the `mic_file` field.
pub(super) fn clip(dir: &Path, name: &str, parts: &[Vec<i16>]) -> String {
    let path: PathBuf = write_wav(&dir.join(name), &concat(parts), RATE);
    path.display().to_string()
}

#[test]
fn vm10_room_noise_at_minus45_dbfs_gives_no_speech_start() {
    // The quiet room of VM-10: -45 dBFS is an RMS of about 0.0056.
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    let noise = super::fixtures::room_noise(3000, 0.005_62, 7);
    // The voice after the noise is the control: the helper does hear the clip.
    let mic = clip(dir.path(), "room.wav", &[noise, voice(1200, 1), quiet(1500)]);
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({ "mic_file": mic })));
    hold_ptt(&mut rig);
    let events = pump(&mut rig, Duration::from_secs(7), |e| count_ev(e, "speech_end") >= 1);
    let starts: Vec<u64> = events
        .iter()
        .filter(|(_, v)| v["ev"] == "speech_start")
        .filter_map(|(_, v)| v["t_ms"].as_u64())
        .collect();
    assert!(
        matches!(starts[..], [t] if t >= 2900),
        "VM-10: room noise at -45 dBFS must not start an utterance, the voice after it does: {starts:?}"
    );
}

#[test]
fn vm12_under_500ms_of_voice_sends_no_request_and_the_long_utterance_sends_one() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    let stt = Fake::start(fixed("check the pods"));
    let mic = clip(
        dir.path(),
        "cough.wav",
        &[quiet(1000), voice(300, 3), quiet(1500), voice(1200, 4), quiet(1500)],
    );
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({ "mic_file": mic, "stt_url": stt.url })));
    hold_ptt(&mut rig);
    let mut events = pump(&mut rig, Duration::from_secs(7), |e| !finals(e).is_empty());
    // The final is answered after the end decision: the request is counted once the final has arrived.
    events.extend(pump(&mut rig, Duration::from_secs(1), |_| false));
    let sent = utterance_requests(&stt, first_speech_start(&events));
    assert_eq!(
        sent.len(),
        1,
        "VM-12: the 300 ms cough sends no request and the 1.2 s utterance sends one (sent {})",
        sent.len()
    );
}

#[test]
fn vm25_f5_a_stock_phrase_on_a_600ms_segment_is_dropped_and_a_400ms_one_sends_nothing() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    let stt = Fake::start(fixed("Thank you."));
    let mic = clip(
        dir.path(),
        "stock.wav",
        &[
            quiet(800),
            voice(400, 5),
            quiet(1500),
            voice(600, 6),
            quiet(1500),
            voice(1000, 7),
            quiet(1500),
        ],
    );
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({ "mic_file": mic, "stt_url": stt.url })));
    hold_ptt(&mut rig);
    let mut events = pump(&mut rig, Duration::from_secs(10), |e| {
        count_ev(e, "speech_end") >= 3 && !finals(e).is_empty()
    });
    // A final is answered after its end decision, so the pump waits for the kept final and drains one more second.
    events.extend(pump(&mut rig, Duration::from_secs(1), |_| false));
    let sent = utterance_requests(&stt, first_speech_start(&events));
    assert_eq!(
        sent.len(),
        2,
        "VM-12: the 400 ms segment sends no request; the 600 and 1000 ms ones do"
    );
    let kept = finals(&events);
    assert_eq!(
        kept.len(),
        1,
        "F5: 'Thank you.' is dropped on the 600 ms segment and kept on the 1000 ms one"
    );
    assert_eq!(kept.first().map(|v| v["text"].clone()), Some(json!("Thank you.")));
}

#[test]
fn vm15_partials_go_out_every_1_5s_while_the_user_speaks_and_the_live_line_shows_the_latest() {
    // Each answer names its request number, so the live line's text shows which partial it is.
    let stt = Fake::start(Arc::new(|_: &Seen, index: usize| Reply {
        status: 200,
        text: format!("heard {}", index + 1),
        delay: Duration::ZERO,
    }));
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    let mic = clip(dir.path(), "talk.wav", &[quiet(500), voice(3200, 8), quiet(1500)]);
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({ "mic_file": mic, "stt_url": stt.url })));
    hold_ptt(&mut rig);
    let events = pump(&mut rig, Duration::from_secs(7), |e| count_ev(e, "speech_end") >= 1);
    let end = events
        .iter()
        .position(|(_, v)| v["ev"] == "speech_end")
        .unwrap_or(events.len());
    let partials: Vec<u64> = events[..end]
        .iter()
        .filter(|(_, v)| v["ev"] == "transcript" && v["kind"] == "partial")
        .filter_map(|(_, v)| {
            v["text"]
                .as_str()
                .and_then(|t| t.strip_prefix("heard "))
                .and_then(|n| n.parse().ok())
        })
        .collect();
    assert!(
        partials.len() >= 2,
        "VM-15: at least two partials while the user speaks for 3 s (got {})",
        partials.len()
    );
    assert!(
        partials.windows(2).all(|w| w[0] < w[1]),
        "VM-15: the live line takes each newer partial in turn: {partials:?}"
    );
}

#[test]
fn vm20_one_final_request_per_utterance_to_the_configured_endpoint_only() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    let stt = Fake::start(fixed("check the pods"));
    let other = Fake::start(fixed("{}"));
    let mic = clip(
        dir.path(),
        "two.wav",
        &[quiet(1000), voice(1200, 1), quiet(1500), voice(1200, 2), quiet(1500)],
    );
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(
        &json!({ "mic_file": mic, "stt_url": stt.url, "tts_url": other.url }),
    ));
    hold_ptt(&mut rig);
    let mut events = pump(&mut rig, Duration::from_secs(9), |e| finals(e).len() >= 2);
    // The second final is answered after its end decision: the pump drains one more second before counting requests.
    events.extend(pump(&mut rig, Duration::from_secs(1), |_| false));
    let sent = utterance_requests(&stt, first_speech_start(&events));
    assert_eq!(
        sent.len(),
        2,
        "VM-20: one final request per utterance (sent {})",
        sent.len()
    );
    for req in &sent {
        assert_eq!(req.path, "/v1/audio/transcriptions", "VM-20: the transcription path");
        assert_eq!(req.host, stt.authority(), "VM-20: the configured endpoint");
        assert!(
            wav_is_16k_mono(&req.body),
            "VM-20: the request carries a 16 kHz mono WAV"
        );
        assert_eq!(
            form_field(&req.body, "language").as_deref(),
            Some("en"),
            "VM-20: language en"
        );
        assert_eq!(
            form_field(&req.body, "temperature").as_deref(),
            Some("0"),
            "VM-20: temperature 0"
        );
    }
    assert_eq!(other.count(), 0, "VM-20: no request goes to any other endpoint");
}

#[test]
fn vm21_an_inert_vocabulary_prompt_is_named_in_the_log_and_voice_still_runs() {
    // The server returns the same text with and without the prompt: the check must name the server setting.
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    let stt = Fake::start(fixed("check the pods"));
    let mic = clip(dir.path(), "one.wav", &[quiet(1000), voice(1200, 9), quiet(1500)]);
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({ "mic_file": mic, "stt_url": stt.url })));
    hold_ptt(&mut rig);
    let mut events = pump(&mut rig, Duration::from_secs(6), |e| !finals(e).is_empty());
    // A final is answered after its end decision, so the pump waits for it and drains one more second.
    events.extend(pump(&mut rig, Duration::from_secs(1), |_| false));
    let warned = events
        .iter()
        .any(|(_, v)| v["kind"] == "vocab_prompt_inert" && v["detail"].as_str().is_some_and(|d| d.contains("-mc")));
    assert!(
        warned,
        "VM-21: the log names the server setting that keeps text context (-mc)"
    );
    let requests = stt.requests();
    assert!(
        requests.iter().any(|r| form_field(&r.body, "prompt").is_some()),
        "VM-21: the check sends a known clip with the prompt"
    );
    assert!(
        requests.iter().any(|r| form_field(&r.body, "prompt").is_none()),
        "VM-21: the check sends the same clip without the prompt"
    );
    assert!(!finals(&events).is_empty(), "VM-21: voice still runs after the warning");
}

#[test]
fn vm21_a_prompt_that_changes_a_word_gives_no_warning() {
    // With the prompt the server answers one text; without it, another: the prompt changes a word, so no warning.
    let stt = Fake::start(Arc::new(|s: &Seen, _: usize| Reply {
        status: 200,
        text: if form_field(&s.body, "prompt").is_some() {
            "check the pods".into()
        } else {
            "check the pot".into()
        },
        delay: Duration::ZERO,
    }));
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    let mic = clip(dir.path(), "one.wav", &[quiet(1000), voice(1200, 9), quiet(1500)]);
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({ "mic_file": mic, "stt_url": stt.url })));
    hold_ptt(&mut rig);
    let events = pump(&mut rig, Duration::from_secs(5), |_| false);
    assert!(
        !events.iter().any(|(_, v)| v["kind"] == "vocab_prompt_inert"),
        "VM-21: a prompt that changes a word is not reported"
    );
    let requests = stt.requests();
    assert!(
        requests.iter().any(|r| form_field(&r.body, "prompt").is_some())
            && requests.iter().any(|r| form_field(&r.body, "prompt").is_none()),
        "control: the check was made, with the prompt and without"
    );
}

#[test]
fn f13_refusing_endpoint_on_an_utterance_stops_capture_and_contacts_no_other_host() {
    let refuse = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&refuse);
    let stt = Fake::start(Arc::new(move |_: &Seen, _: usize| Reply {
        status: if flag.load(Ordering::SeqCst) { 503 } else { 200 },
        text: "check the pods".into(),
        delay: Duration::ZERO,
    }));
    let other = Fake::start(fixed("{}"));
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    let mic = clip(
        dir.path(),
        "three.wav",
        &[
            quiet(500),
            voice(1200, 10),
            quiet(1500),
            voice(1200, 11),
            quiet(1500),
            voice(1200, 12),
            quiet(1500),
        ],
    );
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(
        &json!({ "mic_file": mic, "stt_url": stt.url, "tts_url": other.url }),
    ));
    hold_ptt(&mut rig);
    let mut all = pump(&mut rig, Duration::from_secs(6), |e| !finals(e).is_empty());
    refuse.store(true, Ordering::SeqCst);
    all.extend(pump(&mut rig, Duration::from_secs(9), |_| false));
    let down = all
        .iter()
        .position(|(_, v)| v["ev"] == "error" && v["kind"] == "stt_down");
    let Some(down) = down else {
        panic!("F13: a refused utterance must make the helper emit stt_down");
    };
    let speech_after = all[down..].iter().filter(|(_, v)| v["ev"] == "speech_start").count();
    assert_eq!(
        speech_after, 0,
        "F13: capture stops; no utterance starts after stt_down"
    );
    assert_eq!(other.count(), 0, "F13: no other host is contacted");
}

#[test]
fn race_endpoint_down_during_partials_stops_the_partial_requests() {
    let refuse = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&refuse);
    let stt = Fake::start(Arc::new(move |_: &Seen, _: usize| Reply {
        status: if flag.load(Ordering::SeqCst) { 503 } else { 200 },
        text: "heard".into(),
        delay: Duration::ZERO,
    }));
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    let mic = clip(dir.path(), "long.wav", &[quiet(500), voice(5000, 13), quiet(1500)]);
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({ "mic_file": mic, "stt_url": stt.url })));
    hold_ptt(&mut rig);
    let first = pump(&mut rig, Duration::from_secs(6), |e| {
        e.iter().any(|(_, v)| v["ev"] == "transcript" && v["kind"] == "partial")
    });
    assert!(count_ev(&first, "speech_start") >= 1, "the utterance is open");
    refuse.store(true, Ordering::SeqCst);
    let down = pump(&mut rig, Duration::from_secs(8), |e| has_error(e, "stt_down"));
    assert!(
        has_error(&down, "stt_down"),
        "the refused final makes the helper emit stt_down"
    );
    let at_down = stt.count();
    let _ = pump(&mut rig, Duration::from_secs(3), |_| false);
    let requests = stt.requests();
    let refused = &requests[at_down - 1].body;
    assert!(
        requests[at_down..].iter().all(|r| r.body == *refused),
        "the endpoint went down during partials: only the refused recording is sent again after it"
    );
}

#[test]
fn race_two_utterances_back_to_back_both_finals_are_delivered_once_in_order() {
    // Each final is answered 3 s late, so the second utterance's final goes out while the first is still in flight.
    let stt = Fake::start(Arc::new(|_: &Seen, index: usize| Reply {
        status: 200,
        text: format!("req{}", index + 1),
        delay: Duration::from_secs(3),
    }));
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    let mic = clip(
        dir.path(),
        "pair.wav",
        &[quiet(1000), voice(1200, 14), quiet(1200), voice(1600, 15), quiet(1500)],
    );
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({ "mic_file": mic, "stt_url": stt.url })));
    hold_ptt(&mut rig);
    let events = pump(&mut rig, Duration::from_secs(14), |e| finals(e).len() >= 2);
    let kept = finals(&events);
    assert_eq!(
        kept.len(),
        2,
        "both utterances deliver exactly one final each (got {})",
        kept.len()
    );
    let numbers: Vec<u64> = kept
        .iter()
        .filter_map(|v| {
            v["text"]
                .as_str()
                .and_then(|t| t.strip_prefix("req"))
                .and_then(|n| n.parse().ok())
        })
        .collect();
    assert!(
        numbers.windows(2).all(|w| w[0] < w[1]),
        "the finals come in order: {numbers:?}"
    );
    let starts: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, (_, v))| v["ev"] == "speech_start")
        .map(|(i, _)| i)
        .collect();
    let first_final = events
        .iter()
        .position(|(_, v)| v["ev"] == "transcript" && v["kind"] == "final")
        .unwrap_or(usize::MAX);
    assert!(
        starts.len() >= 2 && starts[1] < first_final,
        "the second utterance starts while the first final is in flight"
    );
}

#[cfg(unix)]
#[test]
fn race_stalled_source_is_reported_and_closes_the_open_utterance() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    let fifo = dir.path().join("mic.fifo");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status();
    assert!(made.is_ok_and(|s| s.success()), "mkfifo is needed for the stall test");
    let bytes = std::fs::read(write_wav(
        &dir.path().join("src.wav"),
        &concat(&[quiet(500), voice(1200, 16)]),
        RATE,
    ))
    .unwrap_or_default();
    let writer_path = fifo.clone();
    let writer_done: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let done_mark = Arc::clone(&writer_done);
    // The writer sends the clip, then holds the FIFO open with no frames for 4 s: a stalled source, not an end of file.
    std::thread::spawn(move || {
        let Ok(mut file) = std::fs::OpenOptions::new().write(true).open(&writer_path) else {
            return;
        };
        let _ = file.write_all(&bytes);
        std::thread::sleep(Duration::from_secs(4));
        if let Ok(mut mark) = done_mark.lock() {
            *mark = Some(Instant::now());
        }
    });
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({ "mic_file": fifo.display().to_string() })));
    hold_ptt(&mut rig);
    let mut events = pump(&mut rig, Duration::from_secs(3), |e| has_error(e, "source_stalled"));
    events.extend(pump(&mut rig, Duration::from_secs(5), |_| false));
    assert!(
        has_error(&events, "source_stalled"),
        "a stalled source is reported as source_stalled"
    );
    let closed = events.iter().find(|(_, v)| v["ev"] == "speech_end").map(|(at, _)| *at);
    let Some(closed) = closed else {
        panic!("the open utterance is closed at the stall, not left hung: no speech_end was reported");
    };
    let done = writer_done.lock().ok().and_then(|g| *g);
    let Some(done) = done else {
        panic!("the writer did not finish");
    };
    assert!(
        closed + Duration::from_millis(500) < done,
        "the utterance is closed at the stall, before the source closes (speech_end came after the source had ended)"
    );
}

/// NOTE 8 (review): this measurement needs the operator's clips and a speech server, so it is ignored by default (it shows
/// as skipped, never as passed). Run it with `--ignored` where both are set; without them it fails, and says why.
#[test]
#[ignore = "needs VOICE_PRIVATE_CLIPS and VOICE_PRIVATE_STT_URL (the operator's clips and speech server); run with --ignored"]
fn vm20_private_clips_word_error_rate() {
    let Some(clips) = std::env::var_os("VOICE_PRIVATE_CLIPS") else {
        panic!(
            "VOICE_PRIVATE_CLIPS is unset: the private clips and the WER measurement cannot run, so no WER is measured"
        );
    };
    let Some(stt_url) = std::env::var_os("VOICE_PRIVATE_STT_URL") else {
        panic!("VOICE_PRIVATE_STT_URL is unset: the endpoint for the private clips is needed, so no WER is measured");
    };
    let stt_url = stt_url.to_string_lossy().into_owned();
    let mut clips_run = 0usize;
    let (mut words, mut errors) = (0usize, 0usize);
    let entries = std::fs::read_dir(&clips).unwrap_or_else(|e| panic!("read the private clip folder: {e}"));
    for entry in entries.flatten() {
        let wav = entry.path();
        if wav.extension().is_none_or(|e| e != "wav") {
            continue;
        }
        let Ok(reference) = std::fs::read_to_string(wav.with_extension("txt")) else {
            continue;
        };
        let work = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
        let secs = std::fs::metadata(&wav).map_or(0, |m| m.len() / 32_000);
        let mut rig = Rig::start(work.path());
        rig.send(&open_cmd(
            &json!({ "mic_file": wav.display().to_string(), "stt_url": stt_url }),
        ));
        hold_ptt(&mut rig);
        let events = pump(&mut rig, Duration::from_secs(secs + 5), |_| false);
        let heard: Vec<String> = finals(&events)
            .iter()
            .filter_map(|v| v["text"].as_str().map(str::to_owned))
            .collect();
        let reference: Vec<&str> = reference.split_whitespace().collect();
        let heard = heard.join(" ");
        let heard: Vec<&str> = heard.split_whitespace().collect();
        words += reference.len();
        errors += word_edits(&reference, &heard);
        clips_run += 1;
    }
    assert!(clips_run > 0, "VOICE_PRIVATE_CLIPS holds no clip with a .txt reference");
    #[expect(clippy::cast_precision_loss, reason = "word counts of a few thousand words")]
    let wer = errors as f64 / words.max(1) as f64;
    // The metric holds counts and the rate only: no transcript text.
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let out = home.join("build/voice-metrics-p3-20261220.json");
    if let Some(parent) = out.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let record = json!({
        "suite": "voice-p3-helper",
        "clips": clips_run,
        "ref_words": words,
        "word_errors": errors,
        "wer": wer,
    });
    let _ = std::fs::write(&out, record.to_string());
    assert!(
        wer <= 0.162,
        "the STT word error rate is at most 16.2% (measured {wer:.3})"
    );
}

/// Word-level edit distance (substitutions, insertions and deletions).
fn word_edits(reference: &[&str], heard: &[&str]) -> usize {
    let mut row: Vec<usize> = (0..=heard.len()).collect();
    for (i, r) in reference.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, h) in heard.iter().enumerate() {
            let cost = usize::from(r != h);
            let next = (prev + cost).min(row[j] + 1).min(row[j + 1] + 1);
            prev = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[heard.len()]
}

/// SHOULD 3 (review; VM-154, F9): an `open_mic` with no canceller probe (`ready.aec` missing) is half duplex since 2026-12-21:
/// the mic closes while a reply plays, and the strip's line goes out as a `notice` of kind `half_duplex`.
#[test]
fn vm154_open_mic_without_a_canceller_is_half_duplex_with_the_notice() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    let mic = clip(dir.path(), "quiet.wav", &[quiet(500)]);
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({ "mic_file": mic })));
    hold_ptt(&mut rig);
    let events = pump(&mut rig, Duration::from_secs(3), |e| {
        e.iter().any(|(_, v)| v["ev"] == "notice")
    });
    let ready = events.iter().find(|(_, v)| v["ev"] == "ready").map(|(_, v)| v.clone());
    assert_eq!(
        ready.as_ref().map(|v| v["aec"].clone()),
        Some(json!("missing")),
        "no probe has run, so the canceller is missing"
    );
    let notice = events
        .iter()
        .find(|(_, v)| v["ev"] == "notice" && v["kind"] == "half_duplex")
        .map(|(_, v)| v["detail"].clone());
    // Operator, 2026-12-21: open mic with no canceller is half duplex (the mic closes while a reply plays), not push to talk.
    assert_eq!(
        notice,
        Some(json!(
            "Echo canceller not active: the mic is closed while a reply plays, and barge-in is off"
        )),
        "VM-154: open mic with no canceller is half duplex, and the strip's line says so"
    );
}
