//! The kitty graphics protocol for the boot animation: the probe that tells whether the terminal draws it, and the APC
//! escapes that transmit an RGBA image, place it over cells and delete it. The encoders are pure; [`detect`] is the
//! only I/O.
//!
//! A frame is transmitted whole with `a=t` (store only), then placed over its cells with `a=p`, and the previous frame's
//! image is deleted (`a=d`). The animation protocol (`a=f`, `a=a`) is not used: it also sends each frame's full data,
//! so it would not save bytes over a whole re-transmit.

use std::io::{self, Read, Write};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::write::ZlibEncoder;

/// Largest base64 payload of one escape sequence (the protocol's limit).
const CHUNK: usize = 4096;
/// The probe: a 1x1 RGB query image (id 31, `a=q` sends no placement), then DA1 (`CSI c`).
const PROBE: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c";
/// Longest sleep between reads while the probe waits for its reply.
const POLL: Duration = Duration::from_millis(2);

/// Whether the terminal draws kitty graphics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    /// The graphics reply arrived before the DA1 reply (or without one, before the timeout).
    Yes,
    /// The DA1 reply arrived with no graphics OK before it, or the graphics reply was an error.
    No,
    /// No usable reply: silence until the timeout, a broken write, or a partial reply. Callers treat it as no.
    Unknown,
}

/// The probe bytes: the kitty graphics query followed by DA1. Write them to the terminal, then read the reply.
pub fn probe_bytes() -> &'static [u8] {
    PROBE
}

/// Reads the probe's reply. `Yes` when a graphics OK comes before the first DA1 reply; `No` when DA1 comes first (or
/// the graphics reply is an error); `Unknown` when neither is complete.
pub fn parse_reply(bytes: &[u8]) -> Support {
    let da1 = find_da1(bytes);
    match (find_graphics_ok(bytes), da1) {
        (Some(ok), Some(da1)) if ok < da1 => Support::Yes,
        (Some(_), None) => Support::Yes,
        (_, Some(_)) => Support::No,
        (None, None) => Support::Unknown,
    }
}

/// Writes the probe to `io` and reads until DA1 or `timeout`, then parses the reply. `io` must not block on read:
/// reads return `WouldBlock` or `TimedOut` when nothing is there (a non-blocking fd, or a read timeout), and the
/// deadline is checked between reads. The reader takes one byte per read and stops at the DA1 reply, so bytes after
/// the reply (typed keys) stay in `io`. Bytes typed before the reply are consumed.
pub fn detect(io: &mut (impl Read + Write), timeout: Duration) -> Support {
    if io.write_all(PROBE).and_then(|()| io.flush()).is_err() {
        return Support::Unknown;
    }
    let deadline = Instant::now() + timeout;
    let mut reply = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if reply.last() == Some(&b'c') && find_da1(&reply).is_some() {
            break;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match io.read(&mut byte) {
            Ok(1) => reply.push(byte[0]),
            Ok(_) => break,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
                ) =>
            {
                thread::sleep(POLL.min(left));
            }
            Err(_) => return Support::Unknown,
        }
    }
    parse_reply(&reply)
}

/// The environment's word on the boot animation: `Some(false)` for `0`, `off`, `false` or `no`; `Some(true)` for `1`,
/// `on`, `true` or `yes` (any case); `None` when unset or not one of those. `SPIDAIR_BOOT` only; the caller decides
/// the rest.
pub fn enabled_by_env(env: impl Fn(&str) -> Option<String>) -> Option<bool> {
    let value = env("SPIDAIR_BOOT")?.trim().to_ascii_lowercase();
    match value.as_str() {
        "0" | "off" | "false" | "no" => Some(false),
        "1" | "on" | "true" | "yes" => Some(true),
        _ => None,
    }
}

/// True when the environment names a terminal that draws kitty graphics: `TERM=xterm-kitty`, `KITTY_WINDOW_ID` set,
/// or `TERM_PROGRAM` is `ghostty`, `WezTerm` or `kitty`. The caller may then skip [`detect`] and assume `Yes` (the boot
/// does so only outside tmux and screen, whose variables are inherited); a wrong hint only costs the probe, because a
/// `No` from the probe still wins when the probe runs.
pub fn kitty_hint(env: impl Fn(&str) -> Option<String>) -> bool {
    env("TERM").as_deref() == Some("xterm-kitty")
        || env("KITTY_WINDOW_ID").is_some()
        || matches!(env("TERM_PROGRAM").as_deref(), Some("ghostty" | "WezTerm" | "kitty"))
}

/// Stores a `w` x `h` RGBA image as id `id` (`a=t`; [`place`] shows it). The payload is base64 in chunks of at most
/// 4096 bytes; the first chunk carries the keys, the rest only `m`. With `compress`, the bytes are zlib-deflated
/// first (`o=z`, see [`deflate`]). `q=2` suppresses the terminal's replies. `rgba` must be `w * h * 4` bytes; the
/// terminal rejects a mismatch.
pub fn transmit(id: u32, w: u32, h: u32, rgba: &[u8], compress: bool) -> Vec<u8> {
    if compress {
        transmit_data(id, w, h, &deflate(rgba), true)
    } else {
        transmit_data(id, w, h, rgba, false)
    }
}

/// [`transmit`] of bytes already deflated (`compressed`) or raw: the caller measures the deflate step on its own.
pub fn transmit_data(id: u32, w: u32, h: u32, raw: &[u8], compressed: bool) -> Vec<u8> {
    let data = STANDARD.encode(raw);
    let mut pieces: Vec<&[u8]> = data.as_bytes().chunks(CHUNK).collect();
    if pieces.is_empty() {
        pieces.push(&[]);
    }
    let zflag = if compressed { ",o=z" } else { "" };
    let mut out = Vec::with_capacity(data.len() + pieces.len() * 16 + 96);
    let last = pieces.len() - 1;
    for (i, piece) in pieces.iter().enumerate() {
        let more = u8::from(i < last);
        if i == 0 {
            let head = format!("\x1b_Ga=t,f=32,i={id},s={w},v={h},q=2{zflag},m={more};");
            out.extend_from_slice(head.as_bytes());
        } else {
            let head = format!("\x1b_Gm={more};");
            out.extend_from_slice(head.as_bytes());
        }
        out.extend_from_slice(piece);
        out.extend_from_slice(b"\x1b\\");
    }
    out
}

/// Places the image `id` (already transmitted) as placement `placement` over `cols` x `rows` cells at the cursor.
/// `z` is the stacking order (negative draws under text). `C=1` keeps the cursor still; `q=2` suppresses replies.
/// Move the cursor first with [`cursor_to`].
pub fn place(id: u32, placement: u32, cols: u16, rows: u16, z: i32) -> Vec<u8> {
    format!("\x1b_Ga=p,i={id},p={placement},c={cols},r={rows},z={z},C=1,q=2\x1b\\").into_bytes()
}

/// Moves the cursor to row `row`, column `col` (both 0-based).
pub fn cursor_to(row: u16, col: u16) -> Vec<u8> {
    format!("\x1b[{};{}H", u32::from(row) + 1, u32::from(col) + 1).into_bytes()
}

/// Deletes image `id`: its placements and its data (`d=I`), so the terminal frees the memory.
pub fn delete(id: u32) -> Vec<u8> {
    format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\").into_bytes()
}

/// zlib (RFC 1950) at the fast level: frames are re-sent every few tens of milliseconds, so speed matters more than
/// ratio.
pub fn deflate(data: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::with_capacity(data.len() / 4), Compression::fast());
    // Writing to a Vec cannot fail, and finish on a Vec-backed encoder returns the buffer.
    let _ = enc.write_all(data);
    enc.finish().unwrap_or_default()
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The start of the first complete `ESC [ ? params c` (DA1 reply).
fn find_da1(bytes: &[u8]) -> Option<usize> {
    let mut from = 0;
    while let Some(at) = find(&bytes[from..], b"\x1b[?") {
        let start = from + at;
        let body = &bytes[start + 3..];
        let n = body.iter().take_while(|b| b.is_ascii_digit() || **b == b';').count();
        if body.get(n) == Some(&b'c') {
            return Some(start);
        }
        from = start + 1;
    }
    None
}

/// The start of the first complete `ESC _ G i=31;OK ESC \` reply.
fn find_graphics_ok(bytes: &[u8]) -> Option<usize> {
    let mut from = 0;
    while let Some(at) = find(&bytes[from..], b"\x1b_G") {
        let start = from + at;
        let body = &bytes[start + 3..];
        if find(body, b"\x1b\\").is_some_and(|end| is_ok_for_31(&body[..end])) {
            return Some(start);
        }
        from = start + 1;
    }
    None
}

/// `keys;payload` of a graphics reply, with `i=31` among the keys and payload `OK`.
fn is_ok_for_31(reply: &[u8]) -> bool {
    let Some(semi) = reply.iter().position(|&b| b == b';') else {
        return false;
    };
    let (keys, payload) = (&reply[..semi], &reply[semi + 1..]);
    payload == b"OK" && keys.split(|&b| b == b',').any(|k| k == b"i=31")
}
