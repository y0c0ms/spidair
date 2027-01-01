//! How soon voice answers, against Agent Hub (operator, 27 Dec 2026: "it worked very well on Agent Hub"): the words are
//! recognised in the pause and not after it, a sentence that sounds finished ends sooner, a short answer is heard, and
//! a phrase that is ready does not wait behind a slow speech server. Through the helper binary, with recorded input and
//! fake services; no device is opened.

use super::p3::{Fake, clip, finals, fixed, pump, quiet, voice};
use super::{Rig, WAIT, open_cmd};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The JSON body of a request, once it is whole.
fn body_of(request: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(request);
    serde_json::from_str(text.split("\r\n\r\n").nth(1)?).ok()
}

/// Answers one request with 60 ms of audio for each character, after `delay` milliseconds.
fn say(mut stream: TcpStream, delay: u64) {
    let mut request = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut body = None;
    while body.is_none() {
        let Ok(n @ 1..) = stream.read(&mut chunk) else { break };
        request.extend_from_slice(&chunk[..n]);
        body = body_of(&request);
    }
    if !request.starts_with(b"POST /v1/audio/speech") {
        let _ = stream.write_all(b"HTTP/1.1 404 X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    }
    std::thread::sleep(Duration::from_millis(delay));
    let chars = body
        .and_then(|b| b["input"].as_str().map(|t| t.chars().count()))
        .unwrap_or(1);
    let pcm = vec![0x10u8; chars * 1440 * 2];
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        pcm.len()
    );
    let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&pcm));
}

/// A speech service that takes `delay` milliseconds for each sentence, one after the other, as a busy CPU does.
fn slow_speech(delay: &Arc<AtomicU64>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a port");
    let port = listener.local_addr().expect("the local address").port();
    let delay = Arc::clone(delay);
    std::thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            say(stream, delay.load(Ordering::SeqCst));
        }
    });
    format!("http://127.0.0.1:{port}")
}

/// The operator heard no acknowledgement: the phrase was ready and waited behind a sentence that took 3 to 12 s.
#[test]
fn a_phrase_that_is_ready_plays_at_once_while_the_speech_server_is_busy() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let delay = Arc::new(AtomicU64::new(0));
    let mic = clip(dir.path(), "quiet.wav", &[quiet(20_000)]);
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({"mic_file": mic, "tts_url": slow_speech(&delay)})));
    assert!(rig.wait_for("ready", WAIT).is_some());
    let say = |text: &str, generation: u64| json!({"cmd": "speak", "gen": generation, "text": text, "voice": "v", "speed": 1.0});
    rig.send(&json!({"cmd": "prepare", "texts": ["Checking."], "voice": "v", "speed": 1.0}));
    let ready = pump(&mut rig, WAIT, |e| e.iter().any(|(_, v)| v["kind"] == "phrase_ready"));
    assert_eq!(ready.last().map(|(_, v)| v["detail"].clone()), Some(json!("Checking.")));
    delay.store(6000, Ordering::SeqCst);
    // A phrase rendered in advance is what the server works on.
    rig.send(&json!({"cmd": "prepare", "texts": ["One moment."], "voice": "v", "speed": 1.0}));
    std::thread::sleep(Duration::from_millis(200));
    let asked = Instant::now();
    rig.send(&say("Checking.", 1));
    let speaking = rig.wait_for("speaking", WAIT).expect("the phrase plays");
    assert_eq!(speaking["gen"], json!(1));
    // At once is a few ms; a busy machine takes longer, but not the six seconds of the request that is under way.
    assert!(asked.elapsed() < Duration::from_secs(3), "after {:?}", asked.elapsed());
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// How much silence ended an utterance of 1.5 s of voice with the words `text`, with the operator's setting of 2 s. By the
/// clock of the helper, which counts the samples of the mic: a busy machine does not change it.
fn silence_after(text: &str) -> u64 {
    let dir = tempfile::tempdir().expect("a temp folder");
    let stt = Fake::start(fixed(text));
    let mic = clip(dir.path(), "said.wav", &[quiet(1000), voice(1500, 4), quiet(6000)]);
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(
        &json!({"mic_file": mic, "stt_url": stt.url, "silence_ms": 2000}),
    ));
    let events = pump(&mut rig, WAIT * 2, |e| !finals(e).is_empty());
    assert_eq!(finals(&events).len(), 1, "{events:?}");
    let at = |ev: &str| {
        let event = events.iter().find(|(_, v)| v["ev"] == ev);
        event.and_then(|(_, v)| v["t_ms"].as_u64()).expect("its time")
    };
    let silence = at("speech_end") - at("speech_start") - 1500;
    assert!(rig.finish(WAIT), "the helper did not exit after close");
    silence
}

/// Agent Hub: 45 percent of the silence for a sentence that sounds finished, 500 ms for a command or an answer. Its words
/// have to be there by then, so both are held only against the 2 s of the setting.
#[test]
fn a_sentence_that_sounds_finished_is_heard_before_the_whole_silence_has_passed() {
    let finished = silence_after("Check the pods.");
    assert!((800..1900).contains(&finished), "a finished sentence: {finished} ms");
    let command = silence_after("Stop.");
    assert!((400..1900).contains(&command), "a command: {command} ms");
}

/// One that stops on "and" goes on: it gets longer than the silence of the setting.
#[test]
fn a_sentence_that_stops_in_the_middle_gets_more_time() {
    let unfinished = silence_after("Check the pods and");
    assert!((3400..3800).contains(&unfinished), "{unfinished} ms");
}

/// "Yes" is 300 ms of voice. After a reply it is an answer, not a cough.
#[test]
fn a_short_answer_to_a_reply_is_recognised() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let stt = Fake::start(fixed("Yes."));
    let mic = clip(dir.path(), "yes.wav", &[quiet(4000), voice(330, 3), quiet(4000)]);
    std::fs::write(dir.path().join("asks.pcm"), vec![0x10u8; 24_000 * 2]).expect("write the sentence");
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(
        &json!({"mic_file": mic, "stt_url": stt.url, "rig_pcm_dir": dir.path()}),
    ));
    assert!(rig.wait_for("ready", WAIT).is_some());
    rig.send(&json!({"cmd": "play", "gen": 1, "pcm_ref": "asks"}));
    let events = pump(&mut rig, WAIT * 2, |e| !finals(e).is_empty());
    assert_eq!(finals(&events).len(), 1, "{events:?}");
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}
