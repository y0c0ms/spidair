//! Input that arrives in one write with nothing after it is read in full: a burst of plain bytes and a large bracketed
//! paste, each followed by Enter in the same write, must reach the agent without any further key press. Before the
//! vendored crossterm fix (`engine/vendor/crossterm.patch`) the reader returned after the first 1024-byte chunk and left
//! the rest unread until the next key, so the Enter here was never read and no request was sent.
#![cfg(unix)]

use std::thread;
use std::time::{Duration, Instant};

use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{ENTER, Harness, Term, user_texts, wait_for_requests};

/// Sends `bytes` in one write (`send_within_wait` fails the test instead of hanging when the child stops reading), then
/// waits for the one request the Enter must send, and returns the text of its user message.
fn sent_in_one_write(bytes: &[u8]) -> String {
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    let term = h.spawn_sized(&[], &[], 80, 24);
    term.wait_for("claud");
    assert!(
        term.send_within_wait(bytes),
        "the write did not finish: the app stopped reading its terminal"
    );
    let requests = wait_for_requests(&h.mock, 1);
    user_texts(&requests[0]).concat()
}

/// 3000 plain bytes and Enter in one write: the Enter is read, and the request carries all 3000 bytes.
#[test]
fn input_burst_of_3000_bytes_arrives_in_full_without_more_keys() {
    let mut bytes = vec![b'x'; 3000];
    bytes.push(b'\r');
    let text = sent_in_one_write(&bytes);
    assert_eq!(text.matches('x').count(), 3000, "the burst's text in the request");
}

/// A 64 KB bracketed paste and Enter in one write: the paste is one message of all 65536 bytes.
#[test]
fn bracketed_paste_of_64k_arrives_in_full_without_more_keys() {
    let mut bytes = b"\x1b[200~".to_vec();
    bytes.extend(std::iter::repeat_n(b'x', 64 * 1024));
    bytes.extend_from_slice(b"\x1b[201~\r");
    let text = sent_in_one_write(&bytes);
    assert_eq!(text.matches('x').count(), 64 * 1024, "the pasted text in the request");
}

/// The gap between the two halves of a sequence that a network or a multiplexer split: far below the reader's wait for the
/// rest of an escape sequence, and long enough for the app to read the first half on its own.
const SPLIT: Duration = Duration::from_millis(5);
/// A gap that counts as split "far below" that wait (50 ms). A test thread the machine stalled for longer sent an Esc key and
/// then text, which is what the engine must read there.
const SPLIT_AT_MOST: Duration = Duration::from_millis(25);

/// Types `before` into a new engine, then an ESC byte and `rest` apart from it. A try whose gap got too long on a stalled
/// machine says nothing about the engine, so it is made again.
fn send_split(before: &[u8], rest: &[u8]) -> (Harness, Term) {
    for _ in 0..10 {
        let h = Harness::new(vec![Reply::Text("ok".into())]);
        let mut term = h.spawn_sized(&[], &[], 80, 24);
        term.wait_for("claud");
        if !before.is_empty() {
            term.send(before);
            term.wait_for(&String::from_utf8_lossy(before));
        }
        let start = Instant::now();
        term.send(b"\x1b");
        thread::sleep(SPLIT);
        term.send(rest);
        if start.elapsed() < SPLIT_AT_MOST {
            return (h, term);
        }
    }
    panic!("the machine stalled this test in ten tries");
}

/// An arrow key whose bytes arrive as ESC and then the rest is the arrow. It used to be an Esc key and the letters `[D`.
#[test]
fn an_arrow_key_split_after_its_escape_is_the_arrow() {
    let (h, mut term) = send_split(b"abc", b"[DX");
    term.wait_for("abXc");
    term.send(ENTER);
    let requests = wait_for_requests(&h.mock, 1);
    assert!(user_texts(&requests[0]).concat().contains("abXc"));
}

/// A paste whose start marker arrives as ESC and then the rest is one paste. Its marker used to be typed as `[200~`, so its
/// first line end was an Enter and sent a part of the paste to the model.
#[test]
fn a_paste_split_after_its_first_escape_is_one_paste() {
    let (h, mut term) = send_split(b"", b"[200~line one\rline two\x1b[201~");
    term.wait_for("line two");
    term.send(ENTER);
    let requests = wait_for_requests(&h.mock, 1);
    let text = user_texts(&requests[0]).concat();
    assert!(
        text.contains("line one\nline two"),
        "the paste is one message: {text:?}"
    );
    assert!(!text.contains("200~"), "the marker is not text: {text:?}");
}

/// A late kitty graphics reply (an APC sequence) arrives at the prompt: it is consumed by the terminal reader, not typed
/// into the prompt and not taken for Alt+`_` or Alt+`\\` (the side panel key).
#[test]
fn a_late_kitty_graphics_reply_is_not_typed_into_the_prompt() {
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    let term = h.spawn_sized(&[], &[], 80, 24);
    term.wait_for("claud");
    assert!(term.send_within_wait(b"\x1b_Gi=31;OK\x1b\\hi\r"));
    let requests = wait_for_requests(&h.mock, 1);
    let text = user_texts(&requests[0]).concat();
    assert_eq!(text.trim(), "hi", "the graphics reply is not prompt text");
}

/// Alt+_ is a key, not the start of a kitty graphics reply: with the ESC and `_` sent on their own, the keys after it
/// still arrive.
#[test]
fn alt_underscore_alone_does_not_swallow_the_keys_after_it() {
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    let mut term = h.spawn_sized(&[], &[], 80, 24);
    term.wait_for("claud");
    term.send(b"\x1b_");
    thread::sleep(Duration::from_millis(100));
    assert!(term.send_within_wait(b"hi\r"));
    let requests = wait_for_requests(&h.mock, 1);
    let text = user_texts(&requests[0]).concat();
    assert!(text.contains("hi"), "the keys after Alt+_ arrive: {text:?}");
}

/// ESC _ followed by text that is not `G` is Alt+_ and that text, not an APC that swallows the keys.
#[test]
fn alt_underscore_before_text_gives_the_key_and_the_text() {
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    let term = h.spawn_sized(&[], &[], 80, 24);
    term.wait_for("claud");
    assert!(term.send_within_wait(b"\x1b_abc\r"));
    let requests = wait_for_requests(&h.mock, 1);
    let text = user_texts(&requests[0]).concat();
    assert!(text.contains("abc"), "the text after Alt+_ arrives: {text:?}");
}

/// An APC reply cut across two reads is still consumed whole: the text after it is not typed and not lost.
#[test]
fn an_apc_reply_split_across_reads_is_ignored() {
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    let mut term = h.spawn_sized(&[], &[], 80, 24);
    term.wait_for("claud");
    term.send(b"\x1b_Gi=31;O");
    thread::sleep(Duration::from_millis(30));
    assert!(term.send_within_wait(b"K\x1b\\hi\r"));
    let requests = wait_for_requests(&h.mock, 1);
    let text = user_texts(&requests[0]).concat();
    assert_eq!(
        text.trim(),
        "hi",
        "the split reply is ignored, the keys after it arrive"
    );
}
