//! `!command` and `@` in the prompt, from the key to the request (issue #114): the command runs and the model is not asked, its
//! output goes with the next message at the end of the same prefix, a resumed session has both, and a file picked with `@` is
//! named in the message.
#![cfg(unix)]

use std::thread;
use std::time::Duration;

use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{ENTER, ESC, Harness, MODEL, user_texts, wait_for_requests};

fn reply(text: &str) -> Reply {
    Reply::Text(text.into())
}

#[test]
fn a_command_runs_and_goes_with_the_next_message_and_is_back_after_a_resume() {
    let h = Harness::new(vec![
        reply("first answer"),
        reply("second answer"),
        reply("third answer"),
    ]);
    std::fs::write(h.cwd.join("listed-by-ls.txt"), "x").unwrap();
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("hello there");
    term.wait_for("first answer");

    term.type_text("!ls; echo $((6*7))");
    term.wait_for("enter runs it here");
    term.send(ENTER);
    term.wait_for("listed-by-ls.txt");
    term.wait_for("the model reads this too");
    term.type_line("!!echo only-$((40+2))-mine");
    term.wait_for("only-42-mine");
    term.wait_for("not sent to the model");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(h.mock.requests().len(), 1, "no command asks the model");

    term.type_line("what do you see");
    term.wait_for("second answer");
    let requests = wait_for_requests(&h.mock, 2);
    let texts = user_texts(&requests[1]);
    let at = texts
        .iter()
        .position(|t| t.contains("Ran `ls; echo $((6*7))`"))
        .expect("the output is told");
    assert!(texts[at].contains("listed-by-ls.txt\n42"), "{texts:?}");
    assert!(
        texts[at + 1..].iter().any(|t| t.contains("what do you see")),
        "in front of the message: {texts:?}"
    );
    assert!(
        !requests[1].to_string().contains("-mine"),
        "the model is not told of the hidden one"
    );
    // Append only: what the first request sent is still the start of the second.
    let before = user_texts(&requests[0]);
    assert_eq!(texts[..before.len()], before[..]);
    assert_eq!(requests[0]["system"], requests[1]["system"]);
    term.quit();

    let mut term = h.spawn(&["--continue"]);
    term.wait_for("second answer");
    term.wait_for("only-42-mine");
    term.wait_for("listed-by-ls.txt");
    term.type_line("and now");
    term.wait_for("third answer");
    let requests = wait_for_requests(&h.mock, 3);
    let after = user_texts(&requests[2]);
    assert_eq!(
        after[..texts.len()],
        texts[..],
        "the resumed conversation is the one the model had"
    );
    term.quit();
}

#[test]
fn esc_stops_a_command_and_quitting_keeps_what_it_printed() {
    let h = Harness::new(vec![reply("an answer")]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("hello");
    term.wait_for("an answer");
    // Sleeps no other test starts, and words that are not in the typed line.
    term.type_line("!echo begun-$((1+1)); sleep 300.0114");
    term.wait_for("begun-2");
    term.wait_for("esc stops it");
    term.send(ESC);
    term.wait_for("stopped");
    term.type_line("!echo again-$((1+2)); sleep 301.0114");
    term.wait_for("again-3");
    term.quit();
    let left = || {
        let found = std::process::Command::new("pgrep")
            .args(["-f", r"^sleep 30[01]\.0114"])
            .output()
            .unwrap();
        !found.stdout.is_empty()
    };
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while left() {
        assert!(std::time::Instant::now() < until, "a command outlived the engine");
        thread::sleep(Duration::from_millis(50));
    }
    let term = h.spawn(&["--continue"]);
    term.wait_for("begun-2");
    term.wait_for("again-3");
}

#[test]
fn an_at_sign_names_a_file_in_the_message() {
    let h = Harness::new(vec![reply("read it")]);
    std::fs::create_dir_all(h.cwd.join("deep/down")).unwrap();
    std::fs::write(h.cwd.join("deep/down/target-file.rs"), "x").unwrap();
    std::fs::write(h.cwd.join(".gitignore"), "*.log\n").unwrap();
    std::fs::write(h.cwd.join("target-file.log"), "x").unwrap();
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_text("explain @targ");
    term.wait_for("→ target-file.rs  deep/down");
    assert!(
        !term.screen().contains("target-file.log"),
        "git ignores it:\n{}",
        term.screen()
    );
    term.send(ENTER);
    term.wait_for("explain @deep/down/target-file.rs");
    term.type_line("please");
    let requests = wait_for_requests(&h.mock, 1);
    let texts = user_texts(&requests[0]);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("explain @deep/down/target-file.rs please")),
        "{texts:?}"
    );
    term.wait_for("read it");
    term.quit();
}

/// A restart hands the session to the next build: the command ends first, and what it printed is in the session.
#[test]
fn a_restart_keeps_what_a_running_command_printed() {
    let h = Harness::new(vec![reply("an answer"), reply("seen")]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("hello");
    term.wait_for("an answer");
    let next = h.second_build();
    term.type_line("!echo begun-$((1+1)); sleep 302.0114");
    term.wait_for("begun-2");
    term.type_line(&format!("/restart {}", next.display()));
    term.wait_for("engine restarted:");
    term.type_line("go on");
    term.wait_for("seen");
    let texts = user_texts(&wait_for_requests(&h.mock, 2)[1]);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("begun-2") && t.contains("(command cancelled)")),
        "{texts:?}"
    );
    term.quit();
}
