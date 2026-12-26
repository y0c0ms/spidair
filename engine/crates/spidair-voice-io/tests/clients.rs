#![expect(
    clippy::expect_used,
    reason = "a test that cannot set up its fixture fails with the message"
)]

//! The speech service clients against a fake endpoint (P2; F12, F13). A refusing endpoint is a clean error value and an
//! `error` event; a fake that answers gives the transcript or the PCM, and the request carries the fields of design 6.

use proptest::prelude::prop_oneof;
use spidair_voice_io::clients::{ClientError, Endpoint, Stt, synthesize, transcribe};
#[cfg(unix)]
use spidair_voice_io::clients::{stt_event, tts_event};
#[cfg(unix)]
use spidair_voice_io::protocol::Event;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;

/// A port nothing listens on: bound, then released. Only the unix tests below use it: on the windows-gnu runner the connect to
/// a released loopback port got no refusal within the 2 s budget (run 50590738852), so the refusal is checked there by
/// `refused_connection_is_a_clean_error_event` in src/clients.rs, from an injected error kind.
#[cfg(unix)]
fn refusing_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a port");
    let port = listener.local_addr().expect("the local address").port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

/// Reads one request (headers and a Content-Length body) and returns the request text.
fn read_request(stream: &mut TcpStream) -> String {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = stream.read(&mut buf).expect("read the request");
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        if let Some(split) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..split]).to_ascii_lowercase();
            let want = head
                .lines()
                .find_map(|l| {
                    l.strip_prefix("content-length: ")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            if data.len() >= split + 4 + want {
                break;
            }
        }
    }
    String::from_utf8_lossy(&data).into_owned()
}

/// Serves one request with `status` and `body` (with optional extra headers); returns the URL and the request thread.
fn serve_once(status: &str, headers: &str, body: Vec<u8>) -> (String, thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a port");
    let url = format!("http://{}", listener.local_addr().expect("the local address"));
    let head = format!("HTTP/1.1 {status}\r\n{headers}Connection: close\r\n\r\n");
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let request = read_request(&mut stream);
        stream.write_all(head.as_bytes()).expect("write the head");
        stream.write_all(&body).expect("write the body");
        request
    });
    (url, handle)
}

fn endpoint(url: &str) -> Endpoint {
    Endpoint::parse(url).expect("a valid endpoint")
}

#[cfg(unix)]
#[test]
fn f12_tts_refused_is_a_clean_error_event() {
    let ep = endpoint(&refusing_url());
    let err = synthesize(&ep, "Hello there.", "am_michael", 1.0).expect_err("a refusing service fails");
    assert_eq!(err, ClientError::Refused, "a refused connection is named as such");
    assert_eq!(
        tts_event(&err),
        Event::Error {
            kind: "tts_down".into(),
            detail: "the service refused the connection".into()
        },
        "F12: the error event names the TTS service, with no text"
    );
}

#[cfg(unix)]
#[test]
fn f13_stt_refused_is_a_clean_error_event() {
    let stt = Stt::new(endpoint(&refusing_url()), None, None);
    let err = transcribe(&stt, &[0u8; 44]).expect_err("a refusing endpoint fails");
    assert_eq!(err, ClientError::Refused);
    assert!(
        matches!(stt_event(&err), Event::Error { ref kind, .. } if kind == "stt_down"),
        "F13: the error event names the STT endpoint"
    );
}

#[test]
fn tts_answer_is_pcm_and_the_request_carries_the_design_fields() {
    let pcm: Vec<u8> = [0i16, 1000, -1000, 32767]
        .iter()
        .flat_map(|s| s.to_le_bytes())
        .collect();
    let (url, handle) = serve_once("200 OK", "Content-Type: application/octet-stream\r\n", pcm);
    let got = synthesize(&endpoint(&url), "Hello there.", "am_michael", 1.25).expect("a PCM answer");
    assert_eq!(got, vec![0, 1000, -1000, 32767]);
    let request = handle.join().expect("the fake ends");
    assert!(
        request.starts_with("POST /v1/audio/speech "),
        "the TTS route: {request:.60}"
    );
    assert!(request.contains("\"input\":\"Hello there.\""), "the input is sent");
    assert!(request.contains("\"voice\":\"am_michael\""), "the voice is sent");
    assert!(request.contains("\"speed\":1.25"), "the speed is sent");
}

#[test]
fn stt_answer_is_the_trimmed_text_with_english_and_temperature_zero() {
    let body = br#"{"text":"  confirm delete  "}"#.to_vec();
    let (url, handle) = serve_once("200 OK", "Content-Type: application/json\r\n", body);
    let stt = Stt::new(endpoint(&url), None, None);
    let text = transcribe(&stt, &[1u8, 2, 3, 4]).expect("a transcript");
    assert_eq!(text, "confirm delete");
    let request = handle.join().expect("the fake ends");
    assert!(request.starts_with("POST /v1/audio/transcriptions "), "the STT route");
    assert!(request.contains("name=\"language\"\r\n\r\nen"), "English");
    assert!(request.contains("name=\"temperature\"\r\n\r\n0"), "temperature 0");
}

#[test]
fn stt_sends_the_model_field_when_one_is_named() {
    let body = br#"{"text":"check the pods"}"#.to_vec();
    let (url, handle) = serve_once("200 OK", "Content-Type: application/json\r\n", body);
    let stt = Stt::new(endpoint(&url), Some("whisper-gpu".into()), None);
    assert_eq!(
        transcribe(&stt, &[1u8, 2, 3, 4]).expect("a transcript"),
        "check the pods"
    );
    let request = handle.join().expect("the fake ends");
    assert!(
        request.contains("name=\"model\"\r\n\r\nwhisper-gpu"),
        "voice.sttModel is sent as the model field"
    );
}

#[test]
fn stt_sends_no_model_field_when_none_is_named() {
    let body = br#"{"text":"check the pods"}"#.to_vec();
    let (url, handle) = serve_once("200 OK", "Content-Type: application/json\r\n", body);
    let stt = Stt::new(endpoint(&url), None, None);
    transcribe(&stt, &[1u8, 2, 3, 4]).expect("a transcript");
    let request = handle.join().expect("the fake ends");
    assert!(
        !request.contains("name=\"model\""),
        "no model field without voice.sttModel"
    );
}

#[test]
fn stt_5xx_on_the_main_endpoint_is_retried_once_on_the_fallback_without_the_model() {
    let (main, main_request) = serve_once("503 Service Unavailable", "", b"busy".to_vec());
    let (fallback, fallback_request) = serve_once(
        "200 OK",
        "Content-Type: application/json\r\n",
        br#"{"text":"from the fallback"}"#.to_vec(),
    );
    let stt = Stt::new(endpoint(&main), Some("whisper-gpu".into()), Some(endpoint(&fallback)));
    assert_eq!(
        transcribe(&stt, &[1u8, 2, 3, 4]).expect("the fallback answers"),
        "from the fallback"
    );
    let main_seen = main_request.join().expect("the main fake ends");
    let fallback_seen = fallback_request.join().expect("the fallback fake ends");
    assert!(
        main_seen.contains("name=\"model\"\r\n\r\nwhisper-gpu"),
        "the main request carries the model"
    );
    assert!(
        !fallback_seen.contains("name=\"model\""),
        "the fallback request carries no model"
    );
}

#[cfg(unix)]
#[test]
fn stt_refused_main_endpoint_is_answered_by_the_fallback() {
    let (fallback, fallback_request) = serve_once(
        "200 OK",
        "Content-Type: application/json\r\n",
        br#"{"text":"from the fallback"}"#.to_vec(),
    );
    let stt = Stt::new(
        endpoint(&refusing_url()),
        Some("whisper-gpu".into()),
        Some(endpoint(&fallback)),
    );
    assert_eq!(
        transcribe(&stt, &[1u8, 2, 3, 4]).expect("the fallback answers"),
        "from the fallback"
    );
    let fallback_seen = fallback_request.join().expect("the fallback fake ends");
    assert!(
        !fallback_seen.contains("name=\"model\""),
        "the fallback request carries no model"
    );
}

#[cfg(unix)]
#[test]
fn stt_4xx_on_the_main_endpoint_is_not_retried_on_the_fallback() {
    let (main, main_request) = serve_once("400 Bad Request", "", b"no".to_vec());
    let stt = Stt::new(endpoint(&main), None, Some(endpoint(&refusing_url())));
    let err = transcribe(&stt, &[1u8, 2, 3, 4]).expect_err("a 400 is an error");
    assert_eq!(
        err,
        ClientError::Status(400),
        "a client error is not a reason to fall back"
    );
    main_request.join().expect("the main fake ends");
}

#[cfg(unix)]
#[test]
fn stt_main_and_fallback_both_refused_is_the_fallbacks_refusal() {
    let stt = Stt::new(endpoint(&refusing_url()), None, Some(endpoint(&refusing_url())));
    let err = transcribe(&stt, &[1u8, 2, 3, 4]).expect_err("both refuse");
    assert_eq!(
        err,
        ClientError::Refused,
        "the error is the refusal that the caller sees"
    );
}

#[test]
fn tts_status_error_is_an_error_not_audio() {
    let (url, handle) = serve_once("500 Internal Server Error", "", b"oops".to_vec());
    let err = synthesize(&endpoint(&url), "x", "am_michael", 1.0).expect_err("a 500 is an error");
    assert_eq!(err, ClientError::Status(500));
    handle.join().expect("the fake ends");
}

#[test]
fn chunked_answer_is_decoded() {
    let chunked = b"4\r\n\x01\x00\x02\x00\r\n4\r\n\x03\x00\x04\x00\r\n0\r\n\r\n".to_vec();
    let (url, handle) = serve_once("200 OK", "Transfer-Encoding: chunked\r\n", chunked);
    let got = synthesize(&endpoint(&url), "x", "am_michael", 1.0).expect("a chunked PCM answer");
    assert_eq!(got, vec![1, 2, 3, 4]);
    handle.join().expect("the fake ends");
}

#[test]
fn a_non_http_answer_is_malformed_not_a_panic() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a port");
    let url = format!("http://{}", listener.local_addr().expect("the local address"));
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let _ = read_request(&mut stream);
        stream.write_all(b"garbage with no header end").expect("write");
    });
    let err = synthesize(&endpoint(&url), "x", "am_michael", 1.0).expect_err("garbage is not an answer");
    assert!(matches!(err, ClientError::Malformed(_)), "got {err:?}");
    handle.join().expect("the fake ends");
}

#[test]
fn endpoint_parse_accepts_http_only() {
    assert!(Endpoint::parse("http://127.0.0.1:8880").is_ok());
    assert!(Endpoint::parse("http://localhost:8080/base/").is_ok());
    assert_eq!(
        Endpoint::parse("https://example.org"),
        Err(ClientError::Url),
        "no TLS in P2"
    );
    assert_eq!(Endpoint::parse("http://host:notaport"), Err(ClientError::Url));
    assert_eq!(Endpoint::parse("http://"), Err(ClientError::Url));
}

#[test]
fn chunk_size_of_the_largest_hex_value_is_an_error_not_a_panic() {
    // Review finding 2: `size + 2` overflowed and `&body[..size]` panicked on a chunk size of ffffffffffffffff.
    for size in [
        "ffffffffffffffff",
        "fffffffffffffffe",
        "fffffffffffffffd",
        "8000000000000000",
    ] {
        let chunked = format!("{size}\r\nabc\r\n0\r\n\r\n").into_bytes();
        let (url, handle) = serve_once("200 OK", "Transfer-Encoding: chunked\r\n", chunked);
        let got = synthesize(&endpoint(&url), "x", "am_michael", 1.0);
        let _ = handle.join();
        assert!(
            got.is_err(),
            "a chunk of {size} bytes is a malformed answer, not audio: {got:?}"
        );
    }
}

proptest::proptest! {
    /// Review finding 2: any chunk size, from 4 up to the largest value (the top of the range is where `size + 2`
    /// overflows), is an error or a clean answer, never a panic.
    #[test]
    fn any_chunk_size_is_an_error_not_a_panic(size in prop_oneof![4u64.., (u64::MAX - 64)..=u64::MAX]) {
        let chunked = format!("{size:x}\r\nabc\r\n0\r\n\r\n").into_bytes();
        let (url, handle) = serve_once("200 OK", "Transfer-Encoding: chunked\r\n", chunked);
        let got = synthesize(&endpoint(&url), "x", "am_michael", 1.0);
        let _ = handle.join();
        proptest::prop_assert!(got.is_err());
    }
}
