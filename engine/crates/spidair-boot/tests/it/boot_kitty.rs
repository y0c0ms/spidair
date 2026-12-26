//! The kitty graphics module: the probe's reply parsing, detection on a mock terminal, the environment hints, and the
//! exact bytes of transmit, place and delete.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use flate2::read::ZlibDecoder;
use spidair_boot::kitty::{
    Support, delete, detect, enabled_by_env, kitty_hint, parse_reply, place, probe_bytes, transmit,
};

const OK_REPLY: &[u8] = b"\x1b_Gi=31;OK\x1b\\";
const DA1: &[u8] = b"\x1b[?62;22c";

/// A terminal that answers with `script`, then stays silent: reads return `WouldBlock` once it is empty. Records the
/// bytes written to it.
struct Mock {
    script: VecDeque<u8>,
    written: Vec<u8>,
    fail_write: bool,
}

impl Mock {
    fn replying(reply: &[u8]) -> Self {
        Self {
            script: reply.iter().copied().collect(),
            written: Vec::new(),
            fail_write: false,
        }
    }

    fn silent() -> Self {
        Self::replying(b"")
    }
}

impl Read for Mock {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.script.pop_front() {
            Some(byte) => {
                buf[0] = byte;
                Ok(1)
            }
            None => Err(io::Error::from(io::ErrorKind::WouldBlock)),
        }
    }
}

impl Write for Mock {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.fail_write {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        self.written.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn probe_is_the_graphics_query_then_da1() {
    assert_eq!(probe_bytes(), b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c");
}

#[test]
fn reply_with_graphics_ok_before_da1_is_yes() {
    let mut reply = OK_REPLY.to_vec();
    reply.extend_from_slice(DA1);
    assert_eq!(parse_reply(&reply), Support::Yes);
}

#[test]
fn graphics_ok_without_da1_yet_is_yes() {
    assert_eq!(parse_reply(OK_REPLY), Support::Yes);
}

#[test]
fn da1_alone_is_no() {
    assert_eq!(parse_reply(DA1), Support::No);
}

#[test]
fn graphics_ok_after_da1_does_not_count() {
    let mut reply = DA1.to_vec();
    reply.extend_from_slice(OK_REPLY);
    assert_eq!(parse_reply(&reply), Support::No);
}

#[test]
fn graphics_error_before_da1_is_no() {
    let reply = b"\x1b_Gi=31;ENOTSUPPORTED: no\x1b\\\x1b[?62c";
    assert_eq!(parse_reply(reply), Support::No);
}

#[test]
fn garbage_and_empty_are_unknown() {
    assert_eq!(parse_reply(b""), Support::Unknown);
    assert_eq!(parse_reply(b"hello, not a terminal\r\n"), Support::Unknown);
    assert_eq!(
        parse_reply(b"\x1b_Gi=7;OK\x1b\\"),
        Support::Unknown,
        "OK for another image id"
    );
}

#[test]
fn partial_replies_are_unknown() {
    assert_eq!(parse_reply(b"\x1b_Gi=31;O"), Support::Unknown);
    assert_eq!(
        parse_reply(b"\x1b_Gi=31;OK"),
        Support::Unknown,
        "OK without ST is not a complete reply"
    );
    assert_eq!(parse_reply(b"\x1b[?6"), Support::Unknown);
}

#[test]
fn detect_reads_yes_from_a_scripted_terminal() {
    let mut term = Mock::replying(&[OK_REPLY, DA1].concat());
    assert_eq!(detect(&mut term, Duration::from_millis(150)), Support::Yes);
    assert_eq!(term.written, probe_bytes());
}

#[test]
fn detect_reads_no_from_a_terminal_without_graphics() {
    let mut term = Mock::replying(DA1);
    assert_eq!(detect(&mut term, Duration::from_millis(150)), Support::No);
}

#[test]
fn detect_on_a_silent_terminal_is_unknown_within_the_timeout() {
    let timeout = Duration::from_millis(150);
    let mut term = Mock::silent();
    let start = Instant::now();
    assert_eq!(detect(&mut term, timeout), Support::Unknown);
    let took = start.elapsed();
    assert!(took >= timeout, "returned early after {took:?}");
    assert!(took < timeout + Duration::from_millis(50), "blocked for {took:?}");
}

#[test]
fn detect_leaves_bytes_after_the_reply_unread() {
    let mut term = Mock::replying(&[DA1, b"q"].concat());
    assert_eq!(detect(&mut term, Duration::from_millis(150)), Support::No);
    assert_eq!(
        term.script.iter().copied().collect::<Vec<u8>>(),
        b"q",
        "the typed key stays in the input"
    );
}

#[test]
fn detect_on_a_failed_write_is_unknown() {
    let mut term = Mock::silent();
    term.fail_write = true;
    assert_eq!(detect(&mut term, Duration::from_millis(150)), Support::Unknown);
}

#[test]
fn spidair_boot_env_switch() {
    let env = |v: &'static str| move |k: &str| (k == "SPIDAIR_BOOT").then(|| v.to_owned());
    for off in ["0", "off", "OFF", "false", "No", " no "] {
        assert_eq!(enabled_by_env(env(off)), Some(false), "{off:?}");
    }
    for on in ["1", "on", "TRUE", "yes"] {
        assert_eq!(enabled_by_env(env(on)), Some(true), "{on:?}");
    }
    assert_eq!(enabled_by_env(env("maybe")), None);
    assert_eq!(enabled_by_env(|_| None), None);
}

#[test]
fn kitty_hint_names_the_kitty_protocol_terminals() {
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |k: &str| pairs.iter().find(|(key, _)| *key == k).map(|(_, v)| (*v).to_owned())
    };
    assert!(kitty_hint(env(&[("TERM", "xterm-kitty")])));
    assert!(kitty_hint(env(&[("KITTY_WINDOW_ID", "3")])));
    assert!(kitty_hint(env(&[("TERM_PROGRAM", "ghostty")])));
    assert!(kitty_hint(env(&[("TERM_PROGRAM", "WezTerm")])));
    assert!(kitty_hint(env(&[("TERM_PROGRAM", "kitty")])));
    assert!(!kitty_hint(env(&[("TERM", "xterm-256color")])));
    assert!(!kitty_hint(env(&[("TERM_PROGRAM", "Apple_Terminal")])));
}

/// Splits a transmit output into its escapes: each is the bytes between `ESC _ G` and `ESC \`.
fn escapes(out: &[u8]) -> Vec<&[u8]> {
    let st: &[u8] = b"\x1b\\";
    let mut parts = Vec::new();
    let mut rest = out;
    while let Some(at) = rest.windows(2).position(|w| w == st) {
        let (esc, tail) = rest.split_at(at);
        assert!(esc.starts_with(b"\x1b_G"), "APC G start: {esc:?}");
        parts.push(&esc[3..]);
        rest = &tail[st.len()..];
    }
    assert!(rest.is_empty(), "bytes after the last ST: {rest:?}");
    parts
}

/// The keys and payload of one transmit escape: `(keys, payload)`.
fn split(esc: &[u8]) -> (&[u8], &[u8]) {
    let Some(semi) = esc.iter().position(|&b| b == b';') else {
        panic!("keys;payload: {esc:?}");
    };
    (&esc[..semi], &esc[semi + 1..])
}

#[test]
fn transmit_chunks_a_10_kb_payload_and_round_trips() {
    // 40 x 64 RGBA is 10240 bytes: 13656 base64 characters, so four chunks (4096, 4096, 4096, 1368).
    let rgba: Vec<u8> = (0..10_240u32).map(|i| (i * 7 % 251) as u8).collect();
    let out = transmit(9, 40, 64, &rgba, false);
    let parts = escapes(&out);
    assert_eq!(parts.len(), 4);

    let mut joined = Vec::new();
    for (i, esc) in parts.iter().enumerate() {
        let (keys, payload) = split(esc);
        let more = if i + 1 < parts.len() { b"m=1" } else { b"m=0" };
        if i == 0 {
            assert_eq!(keys, b"a=t,f=32,i=9,s=40,v=64,q=2,m=1", "first chunk carries the keys");
        } else {
            assert_eq!(keys, more, "continuation chunks carry only m");
        }
        assert!(payload.len() <= 4096, "chunk {i} is {} bytes", payload.len());
        joined.extend_from_slice(payload);
    }
    assert_eq!(STANDARD.decode(&joined).expect("base64"), rgba);
}

#[test]
fn transmit_keys_only_on_the_first_chunk_and_m_is_right_on_each() {
    let rgba = vec![0xAB; 10_240];
    let out = transmit(1, 40, 64, &rgba, false);
    let parts = escapes(&out);
    let flags: Vec<u8> = parts
        .iter()
        .map(|p| {
            let (keys, _) = split(p);
            *keys.last().expect("keys")
        })
        .collect();
    assert_eq!(flags, b"1110", "m=1 on all but the last chunk");
    for (i, p) in parts.iter().enumerate().skip(1) {
        assert!(!p.starts_with(b"a="), "chunk {i} repeats a keys block");
    }
}

#[test]
fn transmit_chunk_boundary_at_exactly_4096_base64_chars() {
    // 3072 raw bytes are 4096 base64 characters: one chunk, m=0.
    let rgba = vec![1u8; 3072];
    let out = transmit(2, 32, 24, &rgba, false);
    let parts = escapes(&out);
    assert_eq!(parts.len(), 1);
    let (keys, payload) = split(parts[0]);
    assert!(keys.ends_with(b"m=0"));
    assert_eq!(payload.len(), 4096);
}

#[test]
fn transmit_empty_image_is_one_empty_last_chunk() {
    let out = transmit(3, 0, 0, b"", false);
    let parts = escapes(&out);
    assert_eq!(parts.len(), 1);
    let (keys, payload) = split(parts[0]);
    assert!(keys.ends_with(b"m=0"));
    assert_eq!(payload, b"");
}

#[test]
fn transmit_compressed_sets_o_z_and_round_trips_through_zlib() {
    let rgba: Vec<u8> = std::iter::repeat_n([0u8, 0, 0, 0], 2000).flatten().collect();
    let out = transmit(4, 50, 40, &rgba, true);
    let parts = escapes(&out);
    let (first, _) = split(parts[0]);
    assert!(
        first.windows(5).any(|w| w == b",o=z,"),
        "o=z among the first keys: {}",
        String::from_utf8_lossy(first)
    );
    let mut joined = Vec::new();
    for esc in &parts {
        joined.extend_from_slice(split(esc).1);
    }
    let zipped = STANDARD.decode(&joined).expect("base64");
    assert!(zipped.len() < rgba.len(), "a transparent frame compresses");
    let mut back = Vec::new();
    ZlibDecoder::new(zipped.as_slice())
        .read_to_end(&mut back)
        .expect("zlib");
    assert_eq!(back, rgba);
}

#[test]
fn place_bytes_are_exact() {
    assert_eq!(
        place(7, 2, 26, 30, -1),
        b"\x1b_Ga=p,i=7,p=2,c=26,r=30,z=-1,C=1,q=2\x1b\\"
    );
}

#[test]
fn delete_bytes_are_exact() {
    assert_eq!(delete(7), b"\x1b_Ga=d,d=I,i=7,q=2\x1b\\");
}
