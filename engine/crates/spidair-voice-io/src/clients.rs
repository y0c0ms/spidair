//! The speech service clients (design 6.1, 6.2): HTTP only, to a local endpoint, on the standard library (no TLS, no
//! extra crate). STT is whisper-compatible (`POST /v1/audio/transcriptions`, multipart). TTS is `POST /v1/audio/speech`
//! with JSON (`input`, `voice`, `speed`) and PCM s16 at 24 kHz back. A refusing or failing service is an error value, never
//! a panic: the caller turns it into an `error` event (F12, F13).

use crate::protocol::Event;
use serde_json::json;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

const CONNECT: Duration = Duration::from_secs(2);
const IO: Duration = Duration::from_secs(120);
/// The answer to the first transcription of a session may wait this long: a server may load its model for that call.
const FIRST_STT: Duration = Duration::from_secs(20);
/// A main transcription service that did not answer in time is asked after its fallback for this long.
const HUNG_FOR: Duration = Duration::from_secs(60);
/// The bytes of a second of the audio sent (16 kHz, 16 bit, mono).
const WAV_SECOND: usize = 32_000;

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
    /// The endpoint's host name has no address.
    Lookup,
}

impl ClientError {
    /// Whether the fallback speech endpoint is tried: a connection that fails or times out, or a 5xx answer (not a
    /// malformed answer, nor a URL that is not usable).
    #[must_use]
    pub fn fails_over(&self) -> bool {
        match self {
            Self::Refused | Self::Timeout | Self::Io | Self::Lookup => true,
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
            Self::Lookup => write!(f, "the service's host name was not found"),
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
    /// Parses `http://host:port[/base]`. A base that ends in `/v1`, as many clients want it, is the same service: the
    /// requests name `/v1` themselves. An IPv6 host is in brackets (`http://[::1]:8880`).
    ///
    /// # Errors
    /// When the URL has another scheme, no host, or a port that is not a number.
    pub fn parse(url: &str) -> Result<Self, ClientError> {
        let rest = url.strip_prefix("http://").ok_or(ClientError::Url)?;
        let (authority, base) = match rest.find('/') {
            Some(i) => (&rest[..i], rest[i..].trim_end_matches('/')),
            None => (rest, ""),
        };
        let base = base.strip_suffix("/v1").unwrap_or(base).trim_end_matches('/');
        let (host, port) = match authority.strip_prefix('[') {
            Some(bracketed) => {
                let (host, port) = bracketed.split_once(']').ok_or(ClientError::Url)?;
                (
                    host,
                    (!port.is_empty()).then_some(port.strip_prefix(':').unwrap_or(port)),
                )
            }
            None => authority
                .rsplit_once(':')
                .map_or((authority, None), |(host, port)| (host, Some(port))),
        };
        let port = port.map_or(Ok(80), |port| port.parse::<u16>().map_err(|_| ClientError::Url))?;
        if host.is_empty() {
            return Err(ClientError::Url);
        }
        Ok(Self {
            host: host.to_owned(),
            port,
            base: base.to_owned(),
        })
    }

    /// The `Host` header: an IPv6 address is in brackets there.
    fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// The speech-to-text service of a session: the main endpoint, the model name sent to it, and an optional fallback
/// endpoint. The fallback is tried once, without the model, when the main one fails over (see `fails_over`). With a
/// fallback, and for the first request of the session, the main one has 20 s and the length of the clip for its answer;
/// after a main one that did not answer in time, the fallback is asked first for a minute.
#[derive(Debug)]
pub struct Stt {
    main: Endpoint,
    model: Option<String>,
    fallback: Option<Endpoint>,
    started: AtomicBool,
    /// The short wait for an answer.
    short: Duration,
    /// Until when the main endpoint counts as hung.
    hung_until: Mutex<Option<Instant>>,
    /// `voice.corrections`.
    corrections: Vec<(String, String)>,
    /// `voice.languages`: none is English only; two or more are detected by the server, among them only.
    languages: Vec<String>,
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
            short: FIRST_STT,
            hung_until: Mutex::new(None),
            corrections: Vec::new(),
            languages: Vec::new(),
        }
    }

    /// With the languages the user speaks (`voice.languages`).
    #[must_use]
    pub fn with_languages(self, languages: Vec<String>) -> Self {
        Self { languages, ..self }
    }

    /// With the user's corrections (`voice.corrections`), made by [`corrected`].
    #[must_use]
    pub fn with_corrections(self, corrections: Vec<(String, String)>) -> Self {
        Self { corrections, ..self }
    }

    /// How long the main endpoint may take for `wav`: a long clip takes longer to recognise.
    fn main_wait(&self, wav: &[u8]) -> Duration {
        let clip = Duration::from_secs(u64::try_from(wav.len() / WAV_SECOND).unwrap_or(0));
        let first = !self.started.swap(true, Ordering::Relaxed);
        if first || self.fallback.is_some() {
            self.short + clip
        } else {
            IO.max(self.short + clip)
        }
    }

    fn hung(&self, now: Instant) -> bool {
        self.hung_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some_and(|until| now < until)
    }

    fn mark_hung(&self, now: Instant) {
        *self.hung_until.lock().unwrap_or_else(PoisonError::into_inner) = Some(now + HUNG_FOR);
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
    if let Some(fallback) = stt.fallback.as_ref()
        && stt.hung(Instant::now())
    {
        match transcribe_at(fallback, None, wav, prompt, IO, &stt.languages) {
            Err(error) if error.fails_over() => {}
            answer => return answer,
        }
    }
    let answer = transcribe_at(
        &stt.main,
        stt.model.as_deref(),
        wav,
        prompt,
        stt.main_wait(wav),
        &stt.languages,
    );
    if answer == Err(ClientError::Timeout) {
        stt.mark_hung(Instant::now());
    }
    match (answer, stt.fallback.as_ref()) {
        (Err(error), Some(fallback)) if error.fails_over() => {
            crate::rig::emit(&Event::Notice {
                kind: "stt_fallback".into(),
                detail: format!("{error}; retried on the fallback endpoint"),
            });
            transcribe_at(fallback, None, wav, prompt, IO, &stt.languages)
        }
        (answer, _) => answer,
    }
}

/// The transcript from `endpoint`, with `model` as the form field when one is given. In one of `languages` (English when
/// none is named): with two or more the server detects the language, and a detection outside them is asked again in the
/// likeliest of them (measured 30 Dec 2026 on the operator's takes: his Portuguese was taken for Turkish, and asked in
/// English it came back translated).
fn transcribe_at(
    endpoint: &Endpoint,
    model: Option<&str>,
    wav: &[u8],
    prompt: Option<&str>,
    wait: Duration,
    languages: &[String],
) -> Result<String, ClientError> {
    let ask = |language: &str, format: &str| request_text(endpoint, model, wav, prompt, wait, (language, format));
    if languages.len() < 2 {
        return crate::stt::parse_text(&ask(languages.first().map_or("en", String::as_str), "json")?);
    }
    let answer = ask("auto", "verbose_json")?;
    match crate::stt::other_language(&answer, languages) {
        Some(language) => crate::stt::parse_text(&ask(&language, "json")?),
        None => crate::stt::parse_text(&answer),
    }
}

/// One transcription request: the answer's body.
fn request_text(
    endpoint: &Endpoint,
    model: Option<&str>,
    wav: &[u8],
    prompt: Option<&str>,
    wait: Duration,
    (language, format): (&str, &str),
) -> Result<Vec<u8>, ClientError> {
    let boundary = "spidairvoiceboundary";
    let mut body = Vec::with_capacity(wav.len() + 512);
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"utterance.wav\"\r\nContent-Type: audio/wav\r\n\r\n").as_bytes());
    body.extend_from_slice(wav);
    body.extend_from_slice(b"\r\n");
    let mut fields = vec![
        ("language", language),
        ("temperature", "0"),
        ("response_format", format),
    ];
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
    request(endpoint, "/v1/audio/transcriptions", &content_type, &body, wait)
}

/// `text` with the corrections of `stt` (`voice.corrections`) made, and the words they replaced.
#[must_use]
pub fn corrected(stt: Option<&Stt>, text: String) -> (String, Vec<String>) {
    match stt.and_then(|stt| spidair_voice::corrections::correct(&text, &stt.corrections)) {
        Some(fixed) => fixed,
        None => (text, Vec::new()),
    }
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

/// A connection to the endpoint: each address of its name in turn (`localhost` is `::1` first, and many services listen
/// on `127.0.0.1` only), and the last failure when none accepts.
fn connect(endpoint: &Endpoint) -> Result<TcpStream, ClientError> {
    let addresses = (endpoint.host.as_str(), endpoint.port)
        .to_socket_addrs()
        .map_err(|_| ClientError::Lookup)?;
    let mut failure = ClientError::Lookup;
    for address in addresses {
        match TcpStream::connect_timeout(&address, CONNECT) {
            Ok(stream) => return Ok(stream),
            Err(e) => failure = classify(&e),
        }
    }
    Err(failure)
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
        "POST {}{path} HTTP/1.1\r\nHost: {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        endpoint.base,
        endpoint.authority(),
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
    use super::{
        ClientError, Endpoint, IO, Stt, WAV_SECOND, classify, corrected, reachable, stt_event, transcribe, tts_event,
    };
    use crate::protocol::Event;
    use std::io::{Error, ErrorKind, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn every_way_to_write_a_local_address_is_the_same_service() {
        let plain = Endpoint::parse("http://127.0.0.1:9000").unwrap();
        for url in [
            "http://127.0.0.1:9000/",
            "http://127.0.0.1:9000/v1",
            "http://127.0.0.1:9000/v1/",
        ] {
            assert_eq!(Endpoint::parse(url).unwrap(), plain, "{url}");
        }
        assert_eq!(Endpoint::parse("http://h/api/v1").unwrap().base, "/api");
        assert_eq!(Endpoint::parse("http://h/v12").unwrap().base, "/v12");
        let six = Endpoint::parse("http://[::1]:8880/v1").unwrap();
        assert_eq!(
            (six.host.as_str(), six.port, six.authority().as_str()),
            ("::1", 8880, "[::1]:8880")
        );
        assert_eq!(Endpoint::parse("http://[::1]").unwrap().port, 80);
        assert_eq!(plain.authority(), "127.0.0.1:9000");
        for url in ["http://[::1", "http://[::1]:x", "http://[]:1", "http://[::1]:"] {
            assert_eq!(Endpoint::parse(url), Err(ClientError::Url), "{url}");
        }
    }

    /// `localhost` is `::1` first here, and the service listens on `127.0.0.1` only.
    #[test]
    fn a_service_on_one_of_the_addresses_of_its_name_is_reached() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_eq!(
            reachable(&Endpoint::parse(&format!("http://localhost:{port}")).unwrap()),
            Ok(())
        );
    }

    #[test]
    fn a_name_with_no_address_is_said_as_that() {
        let nowhere = Endpoint::parse("http://no-such-host.invalid:1").unwrap();
        assert_eq!(reachable(&nowhere), Err(ClientError::Lookup));
        assert!(ClientError::Lookup.fails_over() && ClientError::Lookup.to_string().contains("not found"));
    }

    #[test]
    fn the_wait_for_an_answer_follows_the_clip_and_is_short_when_there_is_a_fallback() {
        let main = || Endpoint::parse("http://127.0.0.1:1").unwrap();
        let minute = vec![0; WAV_SECOND * 60];
        let secs = |n| Duration::from_secs(n);
        let alone = Stt::new(main(), None, None);
        assert_eq!(alone.main_wait(&minute), secs(80), "the first request");
        assert_eq!(alone.main_wait(&minute), IO);
        assert_eq!(
            alone.main_wait(&vec![0; WAV_SECOND * 600]),
            secs(620),
            "ten minutes of speech"
        );
        let backed = Stt::new(main(), None, Some(main()));
        let _ = backed.main_wait(&[]);
        assert_eq!(backed.main_wait(&minute), secs(80));
        let now = Instant::now();
        assert!(!backed.hung(now));
        backed.mark_hung(now);
        assert!(backed.hung(now + secs(59)) && !backed.hung(now + secs(60)));
    }

    /// Answers with `text`; without one the stream comes back unanswered.
    fn reply(mut stream: TcpStream, text: Option<&str>) -> Option<TcpStream> {
        let Some(text) = text else { return Some(stream) };
        // To the end of the form: closing with some of it unread resets the connection.
        let (mut request, mut chunk) = (Vec::new(), [0; 4096]);
        while !request.ends_with(b"boundary--\r\n") {
            match stream.read(&mut chunk) {
                Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                _ => return None,
            }
        }
        let _ = write!(stream, "HTTP/1.1 200 OK\r\n\r\n{{\"text\":\"{text}\"}}");
        None
    }

    /// A service that takes every request and answers with `text`, or never. The count is of its requests.
    fn service(text: Option<&'static str>) -> (Endpoint, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&count);
        std::thread::spawn(move || {
            // A stream kept here stays open with no answer.
            let mut open = Vec::new();
            for stream in listener.incoming().map_while(Result::ok) {
                seen.fetch_add(1, Ordering::SeqCst);
                open.extend(reply(stream, text));
            }
        });
        (Endpoint::parse(&url).unwrap(), count)
    }

    /// A main service that hangs cost its full wait again for every utterance.
    #[test]
    fn after_a_main_service_that_hangs_the_fallback_is_asked_first() {
        let (main, asked) = service(None);
        let (fallback, _) = service(Some("heard"));
        let mut stt = Stt::new(main, None, Some(fallback));
        stt.short = Duration::from_millis(200);
        for _ in 0..3 {
            assert_eq!(transcribe(&stt, &[0; 44]).as_deref(), Ok("heard"));
        }
        assert_eq!(asked.load(Ordering::SeqCst), 1, "the main one hung once");
        // A fallback that answers, but with no usable text, has answered: the main one is not asked for the same clip.
        let (main, asked) = service(Some("main"));
        let (fallback, _) = service(Some("\""));
        let stt = Stt::new(main, None, Some(fallback));
        stt.mark_hung(Instant::now());
        assert!(matches!(transcribe(&stt, &[0; 44]), Err(ClientError::Malformed(_))));
        assert_eq!(asked.load(Ordering::SeqCst), 0);
        // A fallback that is down leaves the main one.
        let (main, asked) = service(Some("main"));
        let gone = Endpoint::parse("http://no-such-host.invalid:1").unwrap();
        let stt = Stt::new(main, None, Some(gone));
        stt.mark_hung(Instant::now());
        assert_eq!(transcribe(&stt, &[0; 44]).as_deref(), Ok("main"));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    /// A service that answers `prompted` to a request with a prompt and `plain` to one without; it keeps the prompts.
    fn prompted_service(prompted: &'static str, plain: &'static str) -> (Endpoint, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&prompts);
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                seen.lock().unwrap().push(answer_by_prompt(stream, prompted, plain));
            }
        });
        (Endpoint::parse(&url).unwrap(), prompts)
    }

    /// One request, read to the end of its form.
    fn read_form(stream: &mut TcpStream) -> String {
        let (mut request, mut chunk) = (Vec::new(), [0; 4096]);
        while !request.ends_with(b"boundary--\r\n") {
            match stream.read(&mut chunk) {
                Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                _ => break,
            }
        }
        String::from_utf8_lossy(&request).into_owned()
    }

    /// Reads one request to the end of its form, answers `prompted` when it has a prompt and `plain` when not, and
    /// returns the prompt (empty for none).
    fn answer_by_prompt(mut stream: TcpStream, prompted: &str, plain: &str) -> String {
        let request = read_form(&mut stream);
        let prompt = request
            .split("name=\"prompt\"\r\n\r\n")
            .nth(1)
            .and_then(|rest| rest.split("\r\n").next())
            .map(str::to_owned);
        let text = if prompt.is_some() { prompted } else { plain };
        let _ = write!(stream, "HTTP/1.1 200 OK\r\n\r\n{{\"text\":\"{text}\"}}");
        prompt.unwrap_or_default()
    }

    /// A service that answers a request with `language=auto` with `detected` (a verbose JSON body), and any other with
    /// the language it was asked in; it keeps the languages asked for.
    fn language_service(detected: &'static str) -> (Endpoint, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                seen.lock().unwrap().push(answer_by_language(stream, detected));
            }
        });
        (Endpoint::parse(&url).unwrap(), asked)
    }

    fn answer_by_language(mut stream: TcpStream, detected: &str) -> String {
        let request = read_form(&mut stream);
        let field = |name: &str| {
            request
                .split(&format!("name=\"{name}\"\r\n\r\n"))
                .nth(1)
                .and_then(|rest| rest.split("\r\n").next())
                .unwrap_or_default()
                .to_owned()
        };
        let (language, format) = (field("language"), field("response_format"));
        let body = if language == "auto" {
            detected.to_owned()
        } else {
            format!("{{\"text\":\"{language}\"}}")
        };
        let _ = write!(stream, "HTTP/1.1 200 OK\r\n\r\n{body}");
        format!("{language}/{format}")
    }

    #[test]
    fn with_two_languages_a_detection_outside_them_is_asked_again_in_the_likeliest() {
        let stt = |main| Stt::new(main, None, None).with_languages(vec!["en".into(), "pt".into()]);
        let romanian = r#"{"text":"Faca aici","language_probabilities":{"ro":0.5,"pt":0.3,"en":0.1}}"#;
        let (main, asked) = language_service(romanian);
        assert_eq!(transcribe(&stt(main), &[0; 44]).as_deref(), Ok("pt"));
        assert_eq!(*asked.lock().unwrap(), ["auto/verbose_json", "pt/json"]);
        let portuguese = r#"{"text":"Abre o sesync.","language_probabilities":{"pt":0.99}}"#;
        let (main, asked) = language_service(portuguese);
        assert_eq!(transcribe(&stt(main), &[0; 44]).as_deref(), Ok("Abre o sesync."));
        assert_eq!(*asked.lock().unwrap(), ["auto/verbose_json"]);
        // One language, or none: every request names it, English by default, as before.
        let (main, asked) = language_service(portuguese);
        assert_eq!(
            transcribe(&Stt::new(main, None, None).with_languages(vec!["pt".into()]), &[0; 44]).as_deref(),
            Ok("pt")
        );
        let (other, before) = language_service(portuguese);
        assert_eq!(transcribe(&Stt::new(other, None, None), &[0; 44]).as_deref(), Ok("en"));
        assert_eq!(
            (asked.lock().unwrap().clone(), before.lock().unwrap().clone()),
            (vec!["pt/json".to_owned()], vec!["en/json".to_owned()])
        );
    }

    /// Review of 3e2540f96: with a word list in the prompt the server's answer added or changed words that were not said
    /// ("Send Den the logs.", "Do not delete sesync.", a lone "Cancel that.", which aborts the run). A spelling check
    /// cannot prove a word was said, so no request carries a list of words.
    #[test]
    fn a_word_list_never_changes_what_the_server_heard() {
        for (prompted, plain) in [
            ("Send Den the logs.", "Send the logs."),
            ("Open the den.", "Open the."),
            ("Do not delete sesync.", "Delete Sessing."),
            ("Cancel that.", "."),
            ("Open the corpprxs.", "Open the."),
        ] {
            let (main, prompts) = prompted_service(prompted, plain);
            let open: crate::protocol::Open = serde_json::from_value(serde_json::json!({
                "device_in": null, "device_out": null, "mode": "open_mic", "silence_ms": 700,
                "stt_url": format!("http://{}:{}", main.host, main.port),
                "vocabulary": ["Den", "sesync", "corpprx"],
            }))
            .expect("an open command");
            let stt = crate::rig::session::speech_to_text(&open).expect("a speech server");
            assert_eq!(transcribe(&stt, &[0; 44]).as_deref(), Ok(plain));
            assert_eq!(*prompts.lock().unwrap(), [""], "{plain}: no prompt is sent");
        }
    }

    #[test]
    fn corrections_keep_the_text_as_it_was_heard() {
        let stt = Stt::new(Endpoint::parse("http://127.0.0.1:1").unwrap(), None, None)
            .with_corrections(vec![("Sessing".into(), "sesync".into())]);
        assert_eq!(
            corrected(Some(&stt), "Open Sessing.".into()),
            ("Open sesync.".to_owned(), vec!["Sessing".to_owned()])
        );
        assert_eq!(
            corrected(Some(&stt), "Open it.".into()),
            ("Open it.".to_owned(), Vec::new())
        );
        assert_eq!(corrected(None, "Sessing".into()), ("Sessing".to_owned(), Vec::new()));
    }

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
