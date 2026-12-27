//! Paste-file in the pty: a big paste is held for the attach dialog, and Attach saves it as a file in the session's
//! attachments folder; the model is sent the reference line that names the file. Uses the interactive harness and
//! its screen and key helpers.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::PathBuf;

use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{ENTER, ESC, Harness, MODEL, user_texts, wait_for_requests};

/// Thirty lines: over the default `minLines` of 25.
fn thirty_lines() -> String {
    (1..=30)
        .map(|i| format!("pasted line {i}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The attachments folder of the session of the harness's cwd: `<agent>/sessions/--<cwd, / as ->--/attachments`.
fn attachments_dir(h: &Harness) -> PathBuf {
    let safe = h.cwd.to_str().unwrap().trim_start_matches('/').replace('/', "-");
    h.agent.join("sessions").join(format!("--{safe}--")).join("attachments")
}

#[test]
fn a_big_paste_is_attached_as_a_file_and_the_model_gets_the_reference_line() {
    let h = Harness::new(vec![Reply::Text("The attached text is read.".into())]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    let text = thirty_lines();
    // A bracketed paste: the app takes it as one paste, not as typed keys.
    let mut paste = ESC.to_vec();
    paste.extend_from_slice(b"[200~");
    paste.extend_from_slice(text.as_bytes());
    paste.extend_from_slice(ESC);
    paste.extend_from_slice(b"[201~");
    term.send(&paste);
    // The offer opens as soon as the paste arrives; Attach is its default item.
    term.wait_for("Pasted 30 lines");
    term.send(ENTER);
    term.wait_for("[Pasted text saved to");
    term.send(ENTER);
    let requests = wait_for_requests(&h.mock, 1);
    let reference = requests
        .iter()
        .flat_map(user_texts)
        .find(|t| t.contains("[Pasted text saved to"))
        .expect("the request carries the reference line");

    let dir = attachments_dir(&h);
    let files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let name = p.file_name().unwrap().to_string_lossy();
            name.starts_with("paste-") && name.ends_with("-1.txt")
        })
        .collect();
    assert_eq!(files.len(), 1, "one saved paste in {}", dir.display());
    let saved = &files[0];
    assert_eq!(std::fs::read_to_string(saved).unwrap(), text);
    assert!(
        reference.contains(&format!("[Pasted text saved to {}:", saved.display())),
        "the reference line names the saved file: {reference}"
    );
    term.wait_for("The attached text is read.");
    term.quit();
}

/// Pasted into a list that is open (the attach offer), a text that is none of its choices becomes the prompt's text. It is
/// sent without the control characters it held, as a paste into the prompt is: the chaos storm's requests held them
/// (nightly of 2026-12-26), and the mock refuses a request with one.
#[test]
fn a_paste_with_control_characters_into_an_open_list_is_sent_without_them() {
    let h = Harness::new(vec![Reply::Text("Only text arrived.".into())]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    let bracketed = |text: &str| format!("\x1b[200~{text}\x1b[201~").into_bytes();
    term.send(&bracketed(&thirty_lines()));
    term.wait_for("Pasted 30 lines");
    term.send(&bracketed("first\nsecond\r\n\x07\x1b[31mred\x1b[0m\x00nul\x7f"));
    term.wait_for("kept for your prompt");
    term.send(ESC);
    term.wait_until_gone("Pasted 30 lines");
    term.wait_for("[31mred");
    term.send(ENTER);
    let requests = wait_for_requests(&h.mock, 1);
    let texts: Vec<String> = requests.iter().flat_map(user_texts).collect();
    assert!(
        texts.iter().any(|t| t == "first\nsecond\n[31mred[0mnul"),
        "the pasted text without its control characters: {texts:?}"
    );
    term.wait_for("Only text arrived.");
    term.quit();
}
