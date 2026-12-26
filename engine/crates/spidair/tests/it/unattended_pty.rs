//! The night of 24 Dec 2026 in a pty, with the built binary: the operator is gone, other programs send messages to the
//! session, and the cache expired. Nothing may wait for an answer nobody gives (`interactive::money_question`), and a
//! program's message is not the operator's return (`spidair send`, `interactive::mail`). The idle clock is the setting
//! `cache-control.unattendedMinutes`, set to seconds; the session's last answer is two hours old.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use spidair_testkit::mock_anthropic::Reply;

use crate::cache_idle_pty::{idle_session, price_the_model};
use crate::interactive_pty::{ENTER, Harness, POLL, Term, WAIT, binary, user_texts, wait_for_requests};
use crate::support::IsolateState;

/// The herdr pane the session believes it runs in.
const PANE: &str = "w9:p1";
const QUESTION: &str = "The provider cache expired";
/// What the transcript says once the cheap answer was taken.
const ALONE: &str = "compacted first, then the work went on";
/// The oldest exchange of the idle session: gone from a compacted request.
const OLDEST: &str = "an earlier question 0 ";

/// The idle session in a terminal, with `patience` seconds without a key until nobody is there, and a `herdr` that logs.
struct Night {
    h: Harness,
    herdr_log: PathBuf,
    term: Term,
}

impl Night {
    fn new(patience: f64) -> Self {
        let h = Harness::new(vec![
            Reply::Text("answer one".into()),
            Reply::Text("answer two".into()),
            Reply::Text("answer three".into()),
        ]);
        price_the_model(&h);
        let session = idle_session(&h);
        let settings = h.agent.join("test-user-settings.json");
        let minutes = json!({"cache-control": {"unattendedMinutes": patience / 60.0}});
        fs::write(&settings, minutes.to_string()).unwrap();
        let (herdr, herdr_log) = (h.agent.join("herdr"), h.agent.join("herdr.log"));
        fs::write(&herdr, "#!/bin/sh\necho \"$*\" >> \"$HERDR_CALLS\"\n").unwrap();
        fs::set_permissions(&herdr, fs::Permissions::from_mode(0o755)).unwrap();
        let term = h.spawn_with(
            &["--session", session.to_str().unwrap()],
            &[
                ("SPIDAIR_USER_SETTINGS", settings.to_str().unwrap()),
                ("HERDR_ENV", "1"),
                ("HERDR_BIN_PATH", herdr.to_str().unwrap()),
                ("HERDR_PANE_ID", PANE),
                ("HERDR_CALLS", herdr_log.to_str().unwrap()),
            ],
        );
        term.wait_for("claud");
        Self { h, herdr_log, term }
    }

    /// `spidair send` from another process, as an alarm calls it.
    fn send(&self, to: &str, text: &str) -> Output {
        self.sender(to, &[text]).output().unwrap()
    }

    /// The command of [`Night::send`] with the message as `words`.
    fn sender(&self, to: &str, words: &[&str]) -> Command {
        let home = self.h.agent.join("sender-home");
        let mut command = Command::new(binary());
        command
            .args(["send", "--to", to, "--from", "wake"])
            .args(words)
            .isolate_state(&home)
            .env("HOME", &home)
            .env("SPIDAIR_AGENT_DIR", &self.h.agent);
        command
    }

    /// Whether herdr was told that the pane waits for the operator.
    fn blocked(&self) -> bool {
        fs::read_to_string(&self.herdr_log).is_ok_and(|log| log.contains("blocked"))
    }

    /// The user texts of the last of `count` requests.
    fn request(&self, count: usize) -> Vec<String> {
        wait_for_requests(&self.h.mock, count);
        user_texts(&self.h.mock.requests()[count - 1])
    }

    /// The screen's words, without its line breaks.
    fn words(&self) -> String {
        self.term.screen().split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

fn has(texts: &[String], part: &str) -> bool {
    texts.iter().any(|text| text.contains(part))
}

/// Whether the oldest exchange is still a message of its own, as before a compaction (its summary may quote it).
fn whole(texts: &[String]) -> bool {
    texts.iter().any(|text| text.starts_with(OLDEST))
}

#[test]
fn a_programs_message_with_nobody_there_is_not_asked_about_and_compacts_first() {
    let night = Night::new(1.0);
    thread::sleep(Duration::from_millis(1_200));
    let sent = night.send(PANE, "check: the build is done");
    let out = String::from_utf8_lossy(&sent.stdout).into_owned();
    assert!(
        sent.status.success() && out.starts_with("sent to idle"),
        "{out} {sent:?}"
    );
    let texts = night.request(1);
    assert!(
        has(&texts, "[wake, a program, not the operator] check: the build is done"),
        "{texts:?}"
    );
    assert!(!whole(&texts), "a large context is not sent as it is");
    night.term.wait_for("the work went on");
    assert!(night.words().contains(ALONE), "{}", night.term.screen());
    assert!(!night.blocked(), "nothing waited for the operator");
}

/// The operator is there when the question comes, then leaves. Alarms that are typed into the pane, as the old ones are,
/// neither answer the question, nor fill its filter, nor keep it open.
#[test]
fn a_question_left_open_is_answered_and_the_alarms_typed_into_it_are_delivered() {
    let mut night = Night::new(4.0);
    night.term.type_line("next question");
    night.term.wait_for(QUESTION);
    for alarm in ["[wake] check: first alarm", "[wake] check: second alarm"] {
        night.term.send(alarm.as_bytes());
        thread::sleep(Duration::from_millis(300));
        night.term.send(ENTER);
    }
    night.term.wait_settled(Duration::from_millis(300));
    let screen = night.term.screen();
    for part in [QUESTION, "Send as is", "Compact first, then send"] {
        assert!(screen.contains(part), "{part:?} is still there:\n{screen}");
    }
    assert!(!screen.contains("No matches"), "{screen}");
    assert!(night.h.mock.requests().is_empty(), "nothing is sent before the answer");
    night.term.wait_for("the work went on");
    assert!(night.blocked(), "herdr was told that the pane waits");
    let texts = night.request(1);
    assert!(has(&texts, "next question") && !whole(&texts), "{texts:?}");
    let texts = night.request(2);
    assert!(has(&texts, "first alarm"), "{texts:?}");
    let all: Vec<String> = night.h.mock.requests().iter().flat_map(user_texts).collect();
    assert!(has(&all, "second alarm"), "{all:?}");
}

/// While the operator is there the question is theirs, also when a program's message raised it.
#[test]
fn the_operator_who_is_there_is_asked_about_a_programs_message() {
    let mut night = Night::new(60.0);
    let first = night.send("idle", "check: the build is done");
    assert!(first.status.success(), "{first:?}");
    night.term.wait_for("Not now (it goes with my next message)");
    let words = night.words();
    assert!(
        words.contains(QUESTION) && words.contains("A program's message waits: [wake,"),
        "{words}"
    );
    assert!(words.contains("(about $0.30)"), "the cost: {words}");
    // A message that comes meanwhile waits in its file, and the sender is told.
    let second = night.send(PANE, "check: second");
    let out = String::from_utf8_lossy(&second.stdout).into_owned();
    assert!(out.starts_with("waits for idle"), "{out}");
    night.term.send(ENTER);
    let texts = night.request(1);
    assert!(whole(&texts) && has(&texts, "the build is done"), "sent as it is");
    let texts = night.request(2);
    assert!(has(&texts, "check: second"), "{texts:?}");
}

#[test]
fn neither_way_of_a_program_ends_away_mode_and_nothing_is_asked_in_it() {
    let mut night = Night::new(60.0);
    night.term.type_line("/afk");
    night.term.wait_for("afk since");
    night.term.type_line("[wake] check: typed");
    assert!(has(&night.request(1), "[wake] check: typed"));
    night.term.wait_for("answer one");
    let sent = night.send(PANE, "check: sent");
    assert!(sent.status.success(), "{sent:?}");
    let all = || -> Vec<String> { night.h.mock.requests().iter().flat_map(user_texts).collect() };
    // Away mode sends reminders of its own, so the message is in one of the next requests.
    let deadline = Instant::now() + WAIT;
    while !has(&all(), "check: sent") {
        assert!(Instant::now() < deadline, "the message did not reach the agent");
        thread::sleep(POLL);
    }
    assert!(!has(&all(), "Away mode off"), "{}", night.term.screen());
    assert!(night.term.screen().contains("afk since"), "{}", night.term.screen());
    assert!(!night.blocked());
}

/// A script pipes its message, or gives it as words; then what else is on its stdin is not the message.
#[test]
fn a_message_comes_from_stdin_only_without_words() {
    let night = Night::new(1.0);
    thread::sleep(Duration::from_millis(1_200));
    let pipe = |words: &[&str], text: &str| {
        let mut sender = night.sender(PANE, words).stdin(Stdio::piped()).spawn().unwrap();
        sender.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
        assert!(sender.wait().unwrap().success());
    };
    pipe(&[], "piped text\n");
    assert!(has(&night.request(1), "not the operator] piped text"));
    night.term.wait_for("answer one");
    pipe(&["in", "words"], "something else");
    let texts = night.request(2);
    assert!(
        texts.iter().any(|t| t.ends_with("not the operator] in words")),
        "{texts:?}"
    );
}

#[test]
fn a_session_that_does_not_run_gets_no_message() {
    let night = Night::new(60.0);
    let refused = night.send("w1:p7", "hello");
    assert_eq!(refused.status.code(), Some(1));
    let error = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(
        error.contains("no running session is w1:p7. Running now:") && error.contains(PANE),
        "{error}"
    );
}
