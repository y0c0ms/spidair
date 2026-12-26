//! The speech service clients (design 6.1, 6.2): HTTP only, to a local endpoint, on the standard library (no TLS, no
//! extra crate). STT is whisper-compatible (`POST /v1/audio/transcriptions`, multipart). TTS is `POST /v1/audio/speech`
//! with JSON (`input`, `voice`, `speed`) and PCM s16 at 24 kHz back. A refusing or failing service is an error value, never
//! a panic: the caller turns it into an `error` event (F12, F13).

use crate::protocol::Event;
use serde_json::json;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const CONNECT: Duration = Duration::from_secs(2);
const IO: Duration = Duration::from_secs(120);
/// The answer to the first transcription of a session may wait this long: a server may load its model for that call.
const FIRST_STT: Duration = Duration::from_secs(20);

/// Why a service call failed. The messages name the failure, never the text sent or received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// The endpoint refused the connection (down, or not listening).
    Refused,
    /// The endpoint did not answer in time.
    Timeout,
    /// Another connection failure.
    Io,
    /// The endpoint answered with an error status.
    Status(u16),
    /// The answer is not what the call expects (the detail is static).
    Malformed(&'static str),
    /// The endpoint URL is not `http://host:port[/base]`.
    Url,
}

impl ClientError {
    /// Whether the fallback speech endpoint is tried: a connection that fails or times out, or a 5xx answer (not a
    /// malformed answer, nor a URL that is not usable).
    #[must_use]
    pub fn fails_over(&self) -> bool {
        match self {
            Self::Refused | Self::Timeout | Self::Io => true,
            Self::Status(code) => *code >= 500,
            Self::Malformed(_) | Self::Url => false,
        }
    }
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused => write!(f, "the service refused the connection"),
            Self::Timeout => write!(f, "the service did not answer in time"),
            Self::Io => write!(f, "the connection to the service failed"),
            Self::Status(code) => write!(f, "the service answered with status {code}"),
            Self::Malformed(what) => write!(f, "the service answer is not usable: {what}"),
            Self::Url => write!(f, "the service URL is not http://host:port"),
        }
    }
}

/// A local HTTP endpoint: host, port and a base path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    host: String,
    port: u16,
    base: String,
}

impl Endpoint {
    /// Parses `http://host:port[/base]`.
    ///
    /// # Errors
    /// When the URL has another scheme, no host, or a port that is not a number.
    pub fn parse(url: &str) -> Result<Self, ClientError> {
        let rest = url.strip_prefix("http://").ok_or(ClientError::Url)?;
        let (authority, base) = match rest.find('/') {
            Some(i) => (&rest[..i], rest[i..].trim_end_matches('/')),
            None => (rest, ""),
        };
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) => (h, p.parse::<u16>().map_err(|_| ClientError::Url)?),
            None => (authority, 80),
        };
        if host.is_empty() {
            return Err(ClientError::Url);
        }
        Ok(Self {
            host: host.to_owned(),
            port,
            base: base.to_owned(),
        })
    }
}

/// The speech-to-text service of a session: the main endpoint, the model name sent to it, and an optional fallback
/// endpoint. The fallback is tried once, without the model, when the main one fails over (see `fails_over`). The first
/// request of the session waits up to 20 s for its answer.
#[derive(Debug)]
pub struct Stt {
    main: Endpoint,
    model: Option<String>,
    fallback: Option<Endpoint>,
    started: AtomicBool,
}

impl Stt {
    /// The service at `main`, with `model` sent to it and `fallback` tried once when it fails over.
    #[must_use]
    pub fn new(main: Endpoint, model: Option<String>, fallback: Option<Endpoint>) -> Self {
        Self {
            main,
            model,
            fallback,
            started: AtomicBool::new(false),
        }
    }
}

/// Speech to text: the transcript of one WAV (16 kHz mono), in English, at temperature 0.
///
/// # Errors
/// When the endpoint refuses, times out, answers with an error status, or answers without a `text` field.
pub fn transcribe(stt: &Stt, wav: &[u8]) -> Result<String, ClientError> {
    transcribe_prompted(stt, wav, None)
}

/// As `transcribe`, with the vocabulary prompt when one is given (VM-21: the form field `prompt`). When the main endpoint
/// fails over and a fallback is named, the fallback is asked once without the model, and the notice `stt_fallback` goes
/// out.
///
/// # Errors
/// As `transcribe`, for the fallback's answer when it was asked.
pub fn transcribe_prompted(stt: &Stt, wav: &[u8], prompt: Option<&str>) -> Result<String, ClientError> {
    let wait = if stt.started.swap(true, Ordering::Relaxed) {
        IO
    } else {
        FIRST_STT
    };
    let answer = transcribe_at(&stt.main, stt.model.as_deref(), wav, prompt, wait);
    match (answer, stt.fallback.as_ref()) {
        (Err(error), Some(fallback)) if error.fails_over() => {
            crate::rig::emit(&Event::Notice {
                kind: "stt_fallback".into(),
                detail: format!("{error}; retried on the fallback endpoint"),
            });
            transcribe_at(fallback, None, wav, prompt, IO)
        }
        (answer, _) => answer,
    }
}

/// One transcription request to `endpoint`, with `model` as the form field when one is given.
fn transcribe_at(
    endpoint: &Endpoint,
    model: Option<&str>,
    wav: &[u8],
    prompt: Option<&str>,
    wait: Duration,
) -> Result<String, ClientError> {
    let boundary = "spidairvoiceboundary";
    let mut body = Vec::with_capacity(wav.len() + 512);
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"utterance.wav\"\r\nContent-Type: audio/wav\r\n\r\n").as_bytes());
    body.extend_from_slice(wav);
    body.extend_from_slice(b"\r\n");
    let mut fields = vec![("language", "en"), ("temperature", "0"), ("response_format", "json")];
    if let Some(model) = model {
        fields.push(("model", model));
    }
    if let Some(prompt) = prompt {
        fields.push(("prompt", prompt));
    }
    for (name, value) in fields {
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes(),
        );
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let answer = request(endpoint, "/v1/audio/transcriptions", &content_type, &body, wait)?;
    crate::stt::parse_text(&answer)
}

/// Text to speech: the PCM (s16, 24 kHz, mono) of `input` in `voice` at `speed`.
///
/// # Errors
/// When the endpoint refuses, times out, answers with an error status, or answers with an odd number of bytes.
pub fn synthesize(endpoint: &Endpoint, input: &str, voice: &str, speed: f64) -> Result<Vec<i16>, ClientError> {
    let body = json!({
        "input": input,
        "voice": voice,
        "speed": speed,
        "response_format": "pcm",
    });
    let bytes = serde_json::to_vec(&body).map_err(|_| ClientError::Malformed("request not encodable"))?;
    let answer = request(endpoint, "/v1/audio/speech", "application/json", &bytes, IO)?;
    if answer.len() % 2 != 0 {
        return Err(ClientError::Malformed("odd PCM length"));
    }
    Ok(answer
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c))
        .collect())
}

/// A synthesised sentence with the time each of its words ends, when the endpoint says so.
#[derive(Debug, Clone, PartialEq)]
pub struct Timed {
    /// The audio (s16, 24 kHz).
    pub pcm: Vec<i16>,
    /// The end of each whitespace-separated word of the input, in milliseconds from the start of the audio.
    pub word_ends_ms: Option<Vec<u64>>,
}

/// Set once the endpoint has no word timestamps (it is not Kokoro-FastAPI, or its `/dev/captioned_speech` failed): the
/// plain endpoint is used from then on.
static NO_CAPTIONS: AtomicBool = AtomicBool::new(false);

/// Synthesises `input` with the word timestamps of Kokoro-FastAPI's `/dev/captioned_speech` when the endpoint has them, else
/// like [`synthesize`] with no timestamps.
///
/// # Errors
/// As [`synthesize`].
pub fn synthesize_timed(endpoint: &Endpoint, input: &str, voice: &str, speed: f64) -> Result<Timed, ClientError> {
    if !NO_CAPTIONS.load(Ordering::Relaxed) {
        match captioned(endpoint, input, voice, speed) {
            Ok(timed) => return Ok(timed),
            Err(_) => NO_CAPTIONS.store(true, Ordering::Relaxed),
        }
    }
    synthesize(endpoint, input, voice, speed).map(|pcm| Timed {
        pcm,
        word_ends_ms: None,
    })
}

fn captioned(endpoint: &Endpoint, input: &str, voice: &str, speed: f64) -> Result<Timed, ClientError> {
    let body = json!({
        "input": input,
        "voice": voice,
        "speed": speed,
        "response_format": "pcm",
        "stream": false,
    });
    let bytes = serde_json::to_vec(&body).map_err(|_| ClientError::Malformed("request not encodable"))?;
    let answer = request(endpoint, "/dev/captioned_speech", "application/json", &bytes, IO)?;
    let value: serde_json::Value =
        serde_json::from_slice(&answer).map_err(|_| ClientError::Malformed("captioned answer is not JSON"))?;
    let audio = value
        .get("audio")
        .and_then(serde_json::Value::as_str)
        .ok_or(ClientError::Malformed("captioned answer has no audio"))?;
    let raw = base64_decode(audio).ok_or(ClientError::Malformed("captioned audio is not base64"))?;
    if raw.len() % 2 != 0 {
        return Err(ClientError::Malformed("odd PCM length"));
    }
    let pcm: Vec<i16> = raw.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c)).collect();
    let tokens: Vec<(String, f64)> = value
        .get("timestamps")
        .and_then(serde_json::Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|t| Some((t.get("word")?.as_str()?.to_owned(), t.get("end_time")?.as_f64()?)))
                .collect()
        })
        .unwrap_or_default();
    // The service's timestamps run a few percent past its own audio: scale them to the audio the helper plays.
    let audio_ms = u64::try_from(pcm.len()).unwrap_or(0) * 1000 / 24_000;
    let mut ends: Option<Vec<u64>> = word_ends(input, &tokens);
    if let Some(list) = ends.as_mut()
        && let Some(&last) = list.last()
        && last > audio_ms
        && last > 0
    {
        for end in list.iter_mut() {
            let end: &mut u64 = end;
            *end = *end * audio_ms / last;
        }
    }
    Ok(Timed {
        pcm,
        word_ends_ms: ends,
    })
}

/// The end of each whitespace-separated word of `input`, from the endpoint's tokens (words and punctuation marks, each
/// with its end time in seconds). `None` when the tokens do not spell exactly the input's words (the text was normalised,
/// for instance a number spoken as words): the caller then paces by length.
#[must_use]
#[expect(clippy::cast_sign_loss, reason = "clamped to zero or more just before")]
#[expect(
    clippy::cast_possible_truncation,
    reason = "a millisecond count of a few minutes of speech fits in u64"
)]
pub fn word_ends(input: &str, tokens: &[(String, f64)]) -> Option<Vec<u64>> {
    let mut next = tokens.iter();
    let mut ends = Vec::new();
    for word in input.split_whitespace() {
        let want = word.chars().count();
        let (mut have, mut end) = (0usize, 0.0f64);
        while have < want {
            let (text, at) = next.next()?;
            have += text.chars().filter(|c| !c.is_whitespace()).count();
            end = *at;
        }
        if have != want || !end.is_finite() {
            return None;
        }
        // Fast speech can start a word a hair before zero.
        ends.push((end.max(0.0) * 1000.0).round() as u64);
    }
    Some(ends)
}

/// Standard base64 (RFC 4648, padding allowed); `None` on a character outside the alphabet.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod timed_tests {
    use super::*;

    fn tok(list: &[(&str, f64)]) -> Vec<(String, f64)> {
        list.iter().map(|(w, t)| ((*w).to_owned(), *t)).collect()
    }

    #[test]
    fn punctuation_tokens_join_the_word_they_follow() {
        let tokens = tok(&[
            ("Hello", 0.35),
            ("there", 0.64),
            (",", 0.68),
            ("a", 1.0),
            ("test", 1.8),
            (".", 1.97),
        ]);
        assert_eq!(
            word_ends("Hello there, a test.", &tokens),
            Some(vec![350, 680, 1000, 1970])
        );
    }

    #[test]
    fn a_hair_before_zero_is_zero() {
        assert_eq!(word_ends("Hi", &tok(&[("Hi", -0.01)])), Some(vec![0]));
    }

    #[test]
    fn tokens_that_do_not_spell_the_input_give_no_timing() {
        let tokens = tok(&[("three", 0.5), ("pods", 1.0)]);
        assert_eq!(word_ends("3 pods", &tokens), None, "a number spoken as a word");
        assert_eq!(word_ends("3 pods", &[]), None);
    }

    #[test]
    fn base64_decodes_with_and_without_padding() {
        assert_eq!(base64_decode("AQIDBA=="), Some(vec![1, 2, 3, 4]));
        assert_eq!(base64_decode("AQID"), Some(vec![1, 2, 3]));
        assert_eq!(base64_decode("A$"), None);
    }
}

/// The `error` event of a failed transcription (F13: the capture stops and the strip says so).
#[must_use]
pub fn stt_event(error: &ClientError) -> Event {
    Event::Error {
        kind: "stt_down".into(),
        detail: error.to_string(),
    }
}

/// The `error` event of a failed synthesis (F12: speech is off and text answers continue).
#[must_use]
pub fn tts_event(error: &ClientError) -> Event {
    Event::Error {
        kind: "tts_down".into(),
        detail: error.to_string(),
    }
}

/// Whether the endpoint accepts a connection. Nothing is sent: a refused or timed-out connection is the error.
///
/// # Errors
/// As the calls above for the connection: refused, timed out, another failure, or an address that is not found.
pub fn reachable(endpoint: &Endpoint) -> Result<(), ClientError> {
    connect(endpoint)?;
    Ok(())
}

/// A connection to the endpoint's address.
fn connect(endpoint: &Endpoint) -> Result<TcpStream, ClientError> {
    let addr = (endpoint.host.as_str(), endpoint.port)
        .to_socket_addrs()
        .map_err(|_| ClientError::Url)?
        .next()
        .ok_or(ClientError::Url)?;
    TcpStream::connect_timeout(&addr, CONNECT).map_err(|e| classify(&e))
}

/// One POST over a fresh connection (HTTP/1.1, `Connection: close`); returns the body of a 2xx answer. `wait` bounds the
/// answer's read.
fn request(
    endpoint: &Endpoint,
    path: &str,
    content_type: &str,
    body: &[u8],
    wait: Duration,
) -> Result<Vec<u8>, ClientError> {
    let mut stream = connect(endpoint)?;
    stream.set_read_timeout(Some(wait)).map_err(|e| classify(&e))?;
    stream.set_write_timeout(Some(IO)).map_err(|e| classify(&e))?;
    let head = format!(
        "POST {}{path} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        endpoint.base,
        endpoint.host,
        endpoint.port,
        body.len()
    );
    stream.write_all(head.as_bytes()).map_err(|e| classify(&e))?;
    stream.write_all(body).map_err(|e| classify(&e))?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| classify(&e))?;
    parse_answer(&raw)
}

fn classify(error: &std::io::Error) -> ClientError {
    match error.kind() {
        ErrorKind::ConnectionRefused => ClientError::Refused,
        ErrorKind::TimedOut | ErrorKind::WouldBlock => ClientError::Timeout,
        _ => ClientError::Io,
    }
}

/// The body of an answer: a 2xx status, with a chunked body decoded when the answer is chunked.
fn parse_answer(raw: &[u8]) -> Result<Vec<u8>, ClientError> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or(ClientError::Malformed("no header end"))?;
    let head = String::from_utf8_lossy(&raw[..split]).to_ascii_lowercase();
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or(ClientError::Malformed("no status line"))?;
    if !(200..300).contains(&status) {
        return Err(ClientError::Status(status));
    }
    let body = &raw[split + 4..];
    if head.contains("transfer-encoding: chunked") {
        dechunk(body)
    } else {
        Ok(body.to_vec())
    }
}

fn dechunk(mut body: &[u8]) -> Result<Vec<u8>, ClientError> {
    let mut out = Vec::new();
    loop {
        let line_end = body
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or(ClientError::Malformed("chunk size missing"))?;
        let size_text = String::from_utf8_lossy(&body[..line_end]).to_string();
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| ClientError::Malformed("chunk size not hex"))?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        // `size` comes from the wire: a size near the top of the range must not overflow (review finding 2).
        let Some(end) = size.checked_add(2) else {
            return Err(ClientError::Malformed("chunk size too large"));
        };
        if body.len() < end {
            return Err(ClientError::Malformed("chunk truncated"));
        }
        out.extend_from_slice(&body[..size]);
        body = &body[end..];
    }
}

#[cfg(test)]
mod tests {
    use super::{ClientError, classify, stt_event, tts_event};
    use crate::protocol::Event;
    use std::io::{Error, ErrorKind};

    /// A refused connection is a clean error event on every OS (F12, F13): the OS error kind maps to `Refused`, and the
    /// events name the service with no text. Deterministic and without a network: the end-to-end refusals of a released
    /// port are unix-only (`tests/clients.rs`, `tests/rig/services.rs`).
    #[test]
    fn refused_connection_is_a_clean_error_event() {
        let err = classify(&Error::from(ErrorKind::ConnectionRefused));
        assert_eq!(err, ClientError::Refused, "a refused connection is named as such");
        assert_eq!(
            tts_event(&err),
            Event::Error {
                kind: "tts_down".into(),
                detail: "the service refused the connection".into()
            },
            "F12: the error event names the TTS service, with no text"
        );
        assert_eq!(
            stt_event(&err),
            Event::Error {
                kind: "stt_down".into(),
                detail: "the service refused the connection".into()
            },
            "F13: the error event names the STT endpoint, with no text"
        );
    }
}
