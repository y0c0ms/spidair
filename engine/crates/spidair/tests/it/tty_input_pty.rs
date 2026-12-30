//! Input that arrives in one write with nothing after it is read in full: a burst of plain bytes and a large bracketed
//! paste, each followed by Enter in the same write, must reach the agent without any further key press. Before the
//! vendored crossterm fix (`engine/vendor/crossterm.patch`) the reader returned after the first 1024-byte chunk and left
//! the rest unread until the next key, so the Enter here was never read and no request was sent.
#![cfg(unix)]

use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, user_texts, wait_for_requests};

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
