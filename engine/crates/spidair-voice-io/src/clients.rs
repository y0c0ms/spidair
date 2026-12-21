//! The speech service clients (design 6.1, 6.2): HTTP only, to a local endpoint, on the standard library (no TLS, no
//! extra crate). STT is whisper-compatible (`POST /v1/audio/transcriptions`, multipart). TTS is `POST /v1/audio/speech`
//! with JSON (`input`, `voice`, `speed`) and PCM s16 at 24 kHz back. A refusing or failing service is an error value, never
//! a panic: the caller turns it into an `error` event (F12, F13).

use crate::protocol::Event;
use serde_json::json;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

const CONNECT: Duration = Duration::from_secs(2);
const IO: Duration = Duration::from_secs(120);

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

/// Speech to text: the transcript of one WAV (16 kHz mono), in English, at temperature 0.
///
/// # Errors
/// When the endpoint refuses, times out, answers with an error status, or answers without a `text` field.
pub fn transcribe(endpoint: &Endpoint, wav: &[u8]) -> Result<String, ClientError> {
    transcribe_prompted(endpoint, wav, None)
}

/// As `transcribe`, with the vocabulary prompt when one is given (VM-21: the form field `prompt`).
///
/// # Errors
/// As `transcribe`.
pub fn transcribe_prompted(endpoint: &Endpoint, wav: &[u8], prompt: Option<&str>) -> Result<String, ClientError> {
    let boundary = "spidairvoiceboundary";
    let mut body = Vec::with_capacity(wav.len() + 512);
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"utterance.wav\"\r\nContent-Type: audio/wav\r\n\r\n").as_bytes());
    body.extend_from_slice(wav);
    body.extend_from_slice(b"\r\n");
    let mut fields = vec![("language", "en"), ("temperature", "0"), ("response_format", "json")];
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
    let answer = request(endpoint, "/v1/audio/transcriptions", &content_type, &body)?;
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
    let answer = request(endpoint, "/v1/audio/speech", "application/json", &bytes)?;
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

/// One POST over a fresh connection (HTTP/1.1, `Connection: close`); returns the body of a 2xx answer.
fn request(endpoint: &Endpoint, path: &str, content_type: &str, body: &[u8]) -> Result<Vec<u8>, ClientError> {
    let mut stream = connect(endpoint)?;
    stream.set_read_timeout(Some(IO)).map_err(|e| classify(&e))?;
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
