//! Hostile persisted state at startup, the state that crashed the operator twice: a Resume title and a first message that
//! are the unicode corpus (`spidair_testkit::hostile`'s pieces, written out), typed draft during the splash, prompts
//! submitted and recalled with Up, one resize. At four terminal sizes the app must stay up and print no panic, on the
//! terminal or in `spidair.log`.
//!
//! The engine persists titles as session files (`session_info` names and first messages, read by the Resume row); a
//! prompt draft and the prompt history are not persisted or reloaded at startup in this build, so the draft comes from
//! typing during the splash and the history from the prompts submitted here.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;
use std::path::Path;
use std::time::Duration;

use serde_json::json;
use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{ENTER, Harness, wait_for_requests};

/// Up arrow: recalls the newest prompt from the history.
const UP: &[u8] = b"\x1b[A";

/// The corpus: ASCII, `»«`, accented and combining letters, ZWJ and variation-selector emoji, wide CJK, fullwidth, an
/// RTL mark, a tab, a lone `/`, and a long word.
const CORPUS: &str = "rename 👩\u{200D}💻 🎟\u{FE0F} café e\u{301} 中文ｆｕｌｌ\u{200F}rtl\tx a/b «quoted» \
     wordy-wordy-wordy-wordy-wordy-wordy-wordy-wordy-wordy-wordy-wordy-wordy-wordy-wordy";

/// Terminal sizes the app is run at, the second one is the resize.
const SIZES: [(u16, u16); 4] = [(20, 6), (40, 12), (80, 24), (213, 48)];

/// Writes the Pi-format session file `file` in `dir` (the folder's session directory) with `lines` after its header.
fn write_session(dir: &Path, file: &str, cwd: &Path, lines: &[String]) {
    let header = json!({"type":"session","version":3,"id":"sess","timestamp":"2026-11-26T00:00:00.000Z",
        "cwd": cwd.to_str().unwrap()})
    .to_string();
    let mut body = header;
    body.push('\n');
    for line in lines {
        body.push_str(line);
        body.push('\n');
    }
    fs::write(dir.join(file), body).unwrap();
}

/// Two earlier sessions of the folder, so the Resume row shows the corpus twice: once as the session's name, once as its
/// first message.
fn seed_sessions(h: &Harness) {
    let dir = spidair_session::default_session_dir(&h.agent, &h.cwd);
    fs::create_dir_all(&dir).unwrap();
    write_session(
        &dir,
        "a-named.jsonl",
        &h.cwd,
        &[
            json!({"type":"session_info","id":"n1","parentId":"sess","timestamp":"2026-11-26T00:00:03.000Z",
            "name": format!("»{CORPUS}")})
            .to_string(),
        ],
    );
    write_session(
        &dir,
        "b-first.jsonl",
        &h.cwd,
        &[
            json!({"type":"message","id":"u1","parentId":"sess","timestamp":"2026-11-26T00:00:01.000Z",
            "message":{"role":"user","content":[{"type":"text","text": format!("«{CORPUS}»")}],
                "timestamp":1_795_652_051_000_u64}})
            .to_string(),
        ],
    );
}

/// Starts the app at `size`, types the corpus as a draft during the splash, submits it and a second prompt (two history
/// entries), recalls one with Up, resizes to the next size, and checks the app is still running with no panic.
fn startup_with_hostile_state(size: (u16, u16), resized: (u16, u16)) {
    let h = Harness::new(vec![Reply::Text("ok".into()), Reply::Text("ok".into())]);
    seed_sessions(&h);
    let mut term = h.spawn_sized(&[], &[("SPIDAIR_BOOT", "1")], size.0, size.1);
    // The draft is typed during the splash (the keys wait in the editor). The model name shows on the first screen at
    // every size, cut or not, and is the sign that the editor is up.
    term.send(format!("»{CORPUS}").as_bytes());
    term.wait_for("claud");
    // The Resume row is drawn from 56 columns. Only the session found by its first message starts with `«rename`: the
    // draft and the session's name start with `»`.
    if size.0 >= 56 {
        term.wait_for("«rename");
    }
    term.send(ENTER);
    wait_for_requests(&h.mock, 1);
    // The first turn ends before the second prompt is typed: a prompt sent during a turn is queued, not submitted.
    term.wait_settled(Duration::from_millis(400));
    term.send(format!("second {CORPUS}").as_bytes());
    term.send(ENTER);
    wait_for_requests(&h.mock, 2);
    term.send(UP);
    term.resize(resized.0, resized.1);
    term.wait_settled(Duration::from_millis(400));
    assert!(
        term.is_running(),
        "the app exited at {size:?} then {resized:?}:\n{}",
        term.screen()
    );
    let log = fs::read_to_string(h.agent.join("spidair.log")).unwrap_or_default();
    assert!(
        !term.raw().contains("panicked"),
        "a panic on the terminal at {size:?}:\n{}",
        term.raw()
    );
    assert!(!log.contains("panicked"), "a panic in spidair.log at {size:?}:\n{log}");
    // No quit: the quit's hint is not drawn at 20 columns, and dropping the terminal stops the child.
}

#[test]
fn hostile_persisted_state_at_20x6() {
    startup_with_hostile_state(SIZES[0], SIZES[1]);
}

#[test]
fn hostile_persisted_state_at_40x12() {
    startup_with_hostile_state(SIZES[1], SIZES[2]);
}

#[test]
fn hostile_persisted_state_at_80x24() {
    startup_with_hostile_state(SIZES[2], SIZES[3]);
}

#[test]
fn hostile_persisted_state_at_213x48() {
    startup_with_hostile_state(SIZES[3], SIZES[0]);
}
