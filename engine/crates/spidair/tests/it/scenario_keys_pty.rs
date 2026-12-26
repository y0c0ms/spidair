//! Scenario group 10: key storms inside the modal surfaces: the ask questionnaire, the plan approval (the Plan tab's
//! `a`/`d`/`c`), the overwrite confirm box, and the filters of the side tabs (Files, Git, Inbox). Random keys (arrows,
//! Enter, Tab, Space, Backspace, Esc, letters and digits, Alt chords) are sent in bulk. The app must stay up with no
//! panic, and the confirm box must not overwrite a file without a yes (its storm has no key that can answer yes).
//!
//! Unix only (pseudo-terminals). Slow: several sessions and a few hundred keys each (run with the pty group).
#![cfg(unix)]

use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use spidair_testkit::mock_anthropic::Reply;

use crate::chaos_pty::Rng;
use crate::interactive_pty::{ENTER, Harness, MODEL, Term};
use crate::side_focus_pty::session;

/// Keys a person presses in a dialog: cursor keys, the answer keys, Esc and Backspace, and digits (ask options).
const DIALOG_KEYS: &[&[u8]] = &[
    b"\x1b[A", b"\x1b[B", b"\x1b[C", b"\x1b[D", b"\r", b"\t", b" ", b"\x7f", b"\x1b", b"a", b"d", b"c", b"n", b"1",
    b"2", b"9", b"x", b"/", b"\x1b1", b"\x1b9",
];

/// The keys of the overwrite confirm that cannot answer yes: no `y`, and no arrow or Tab, which move off its default No.
const NO_KEYS: &[&[u8]] = &[
    b"n", b"\x1b", b"\r", b" ", b"\x7f", b"a", b"d", b"c", b"1", b"2", b"9", b"x",
];

/// Keys for the side tabs' filters: the same keys, and text that a search takes.
const FILTER_TEXT: &[&[u8]] = &[
    b"f",
    b"i",
    b"l",
    b"e",
    b"g",
    b"i",
    b"t",
    b"\xe4\xb8\xad",
    b"\xf0\x9f\x8e\x9f",
    b"?",
];

/// Sends `steps` random keys from `keys` (and filter text when `text` is set), checking that the app is up after each.
fn storm(term: &mut Term, rng: &mut Rng, keys: &[&[u8]], text: &[&[u8]], steps: usize, context: &str) {
    for step in 0..steps {
        let key = if !text.is_empty() && rng.below(3) == 0 {
            *rng.pick(text)
        } else {
            *rng.pick(keys)
        };
        term.send(key);
        if step % 10 == 0 {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            term.is_running(),
            "the app exited in {context} at step {step}:\n{}",
            term.screen()
        );
    }
    term.wait_settled(Duration::from_millis(200));
}

/// Asserts no panic on the terminal or in the log, and that the app is up.
fn assert_up(h: &Harness, term: &mut Term, context: &str) {
    assert!(term.is_running(), "the app exited ({context}):\n{}", term.screen());
    assert!(!term.raw().contains("panicked"), "a panic on the terminal ({context})");
    let log = std::fs::read_to_string(h.agent.join("spidair.log")).unwrap_or_default();
    assert!(!log.contains("panicked"), "a panic in spidair.log ({context}):\n{log}");
}

/// Waits until the screen shows `text`, or fails with the screen.
fn wait_screen(term: &Term, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !term.screen().contains(text) {
        assert!(
            Instant::now() < deadline,
            "{text:?} not on the screen:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// The two-question questionnaire of the ask tool, as the mock scripts it.
fn questionnaire() -> serde_json::Value {
    let question = |text: &str, header: &str, labels: &[&str], multi: bool| {
        let options: Vec<_> = labels
            .iter()
            .map(|label| json!({"label": label, "description": format!("The {label} option")}))
            .collect();
        json!({"question": text, "header": header, "options": options, "multiSelect": multi})
    };
    json!({"questions": [
        question("Which database should we use?", "Database", &["Postgres", "SQLite"], false),
        question("Which features should we enable?", "Features", &["Auth", "Billing", "Search"], true),
    ]})
}

#[test]
fn a_key_storm_inside_the_ask_questionnaire_keeps_the_app_up() {
    let h = Harness::new(vec![Reply::ToolUse {
        id: "toolu_ask_storm".into(),
        name: "use_tool".into(),
        input: json!({"name": "ask_user_question", "arguments": questionnaire()}),
        then_text: "questionnaire done".into(),
    }]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("ask me a question, then set up the project");
    wait_screen(&term, "Which database should we use?");
    let mut rng = Rng::new(98_765);
    storm(&mut term, &mut rng, DIALOG_KEYS, &[], 300, "the ask questionnaire");
    assert_up(&h, &mut term, "after the ask storm");
    term.quit();
}

#[test]
fn a_key_storm_on_the_plan_approval_keeps_the_app_up() {
    let h = Harness::new(vec![
        Reply::ToolUse {
            id: "toolu_plan_storm".into(),
            name: "propose_plan".into(),
            input: json!({"plan": "1. read the code\n2. write the fix"}),
            then_text: "waiting for approval".into(),
        },
        Reply::Text("done".into()),
    ]);
    let mut term = h.spawn(&["--plan"]);
    term.wait_for(MODEL);
    term.type_line("plan the fix");
    wait_screen(&term, "1. read the code");
    let mut rng = Rng::new(9_001);
    storm(&mut term, &mut rng, DIALOG_KEYS, &[], 300, "the plan approval");
    assert_up(&h, &mut term, "after the plan storm");
    term.quit();
}

#[test]
fn a_key_storm_on_the_overwrite_confirm_keeps_the_app_up() {
    let write = Reply::ToolUse {
        id: "toolu_write_confirm".into(),
        name: "write".into(),
        input: json!({"path": "a.txt", "content": "two\n"}),
        then_text: "Changed a.".into(),
    };
    let h = Harness::new(vec![write]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("change a");
    term.wait_for("Changed a.");
    term.wait_settled(Duration::from_millis(300));
    std::fs::write(h.cwd.join("a.txt"), "by the user\n").unwrap();

    term.type_line("/rewind");
    term.wait_for("Rewind to which turn?");
    term.send(ENTER);
    term.wait_for("Turn #1: change a");
    term.send(ENTER);
    term.wait_for("Overwrite 1 files changed outside the agent?");

    // Every answer the storm can give is no, so the user's content stays.
    let mut rng = Rng::new(31_337);
    storm(&mut term, &mut rng, NO_KEYS, &[], 200, "the overwrite confirm");
    assert_up(&h, &mut term, "after the confirm storm");
    let after = std::fs::read_to_string(h.cwd.join("a.txt")).ok();
    assert_eq!(
        after.as_deref(),
        Some("by the user\n"),
        "the file was overwritten without a yes"
    );
    term.quit();
}

#[test]
fn a_key_storm_in_the_side_tab_filters_keeps_the_app_up() {
    let (h, mut term) = session();
    let mut rng = Rng::new(7_777);
    // Each alt+digit opens a tab (the ones the app has); `/` opens its search and the storm types into it.
    for digit in 1..=9u8 {
        term.send(&[0x1b, b'0' + digit]);
        thread::sleep(Duration::from_millis(60));
        term.send(b"/");
        storm(
            &mut term,
            &mut rng,
            DIALOG_KEYS,
            FILTER_TEXT,
            120,
            &format!("the filter of tab alt+{digit}"),
        );
        assert_up(&h, &mut term, &format!("after the storm on tab alt+{digit}"));
    }
    // No quit here: Enter on a file or a file-view key can open `$EDITOR` (the operator's editor, a feature), which
    // swallows Ctrl+C. The child is killed when `term` drops.
}
