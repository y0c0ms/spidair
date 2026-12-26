//! Sessions whose file was damaged or could not be written, and the commands on them, end to end in a pty against the Anthropic mock: the built binary resumes them, shows
//! their conversation and saves what follows. Unix only (pseudo-terminals).

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use spidair_session::Session;
use spidair_testkit::mock_anthropic::Reply;
use spidair_types::{Message, UserMessage};

use crate::interactive_pty::{Harness, MODEL};
use crate::night_sessions_kill::{complete_lines, request_with, the_session_file, wait_for_file};

/// A harness whose folder has one session, made by a first run of the binary: `first prompt` and its answer.
pub(crate) fn harness_with_session(then: &[&str]) -> (Harness, PathBuf) {
    let replies = std::iter::once("first answer").chain(then.iter().copied());
    let h = Harness::new(replies.map(|text| Reply::Text(text.into())).collect());
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("first prompt");
    term.wait_for("first answer");
    term.quit();
    let file = the_session_file(&h.agent);
    (h, file)
}

/// How many entry lines of the session file hold `text`.
fn lines_with(file: &Path, text: &str) -> usize {
    complete_lines(file).iter().filter(|line| line.contains(text)).count()
}

#[test]
fn a_large_session_with_a_cut_last_newline_is_resumed_twice_and_keeps_every_entry() {
    let (h, file) = harness_with_session(&["answer after the cut"]);
    let mut session = Session::open(&file).unwrap();
    // Over the size from which a session gets an index, in an entry the model never sees.
    session
        .append_custom("filler", Some("x".repeat(1_200_000).into()))
        .unwrap();
    session
        .append_message(Message::User(UserMessage::new("last before the cut")))
        .unwrap();
    drop(session);
    let len = fs::metadata(&file).unwrap().len();
    fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_len(len - 1)
        .unwrap();

    let mut first = h.spawn(&["-c"]);
    first.wait_for("last before the cut");
    first.quit();
    let mut second = h.spawn(&["-c"]);
    second.wait_for("last before the cut");
    second.type_line("prompt after the cut");
    second.wait_for("answer after the cut");
    second.quit();
    assert_eq!(lines_with(&file, "last before the cut"), 1);
    assert_eq!(lines_with(&file, "prompt after the cut"), 1);
}

#[test]
fn a_session_with_half_an_emoji_resumes_and_takes_the_next_prompt() {
    let (h, file) = harness_with_session(&["second answer"]);
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, text.replace("first answer", "first \\ud83d answer")).unwrap();
    let mut term = h.spawn(&["-c"]);
    term.wait_for("first prompt");
    term.type_line("second prompt");
    term.wait_for("second answer");
    let body = request_with(&h, "second prompt");
    assert!(body.to_string().contains("first \u{fffd} answer"), "{body}");
    term.quit();
}

/// The session file cannot take a write for a while (here a directory is in its place; a full disk is the usual cause),
/// then it can again: the messages of that while are written, in order, and the operator is told of both.
#[test]
fn messages_of_a_while_the_file_takes_no_write_are_saved_once_it_does() {
    let (h, file) = harness_with_session(&["answer two", "answer three", "answer four"]);
    let mut term = h.spawn(&["-c"]);
    term.wait_for("first answer");
    let aside = file.with_extension("aside");
    fs::rename(&file, &aside).unwrap();
    fs::create_dir(&file).unwrap();
    term.type_line("prompt two");
    term.wait_for("answer two");
    term.wait_settled(Duration::from_millis(400));
    term.type_line("prompt three");
    term.wait_for("answer three");
    fs::remove_dir(&file).unwrap();
    fs::rename(&aside, &file).unwrap();
    term.type_line("prompt four");
    term.wait_for("answer four");
    term.wait_settled(Duration::from_millis(400));
    wait_for_file(&file, "answer four");
    term.quit();
    let texts: Vec<String> = Session::open(&file)
        .unwrap()
        .user_messages()
        .unwrap()
        .into_iter()
        .rev()
        .map(|user| user.text)
        .collect();
    assert_eq!(texts.len(), 4, "{texts:?}");
    for (text, want) in texts
        .iter()
        .zip(["first prompt", "prompt two", "prompt three", "prompt four"])
    {
        assert!(text.starts_with(want), "{texts:?}");
    }
    for answer in ["answer two", "answer three", "answer four"] {
        assert_eq!(lines_with(&file, answer), 1, "{answer}");
    }
}

#[test]
fn a_read_only_session_says_once_that_nothing_is_saved_and_how_to_keep_it() {
    let (h, file) = harness_with_session(&["answer two", "answer three"]);
    let mut text = fs::read_to_string(&file).unwrap();
    text.push_str("{\"type\":\"future_kind\",\"payload\":1}\n");
    fs::write(&file, text).unwrap();
    let mut term = h.spawn(&["-c"]);
    term.wait_for("first answer");
    term.wait_settled(Duration::from_millis(400));
    term.type_line("prompt two");
    term.wait_for("answer two");
    term.type_line("prompt three");
    term.wait_for("answer three");
    term.wait_settled(Duration::from_millis(400));
    let screen = term.screen();
    assert_eq!(
        screen.matches("this session is read-only").count(),
        1,
        "said once:\n{screen}"
    );
    assert!(
        screen.contains("/clone saves to a new file"),
        "the way out is on the screen:\n{screen}"
    );
    term.quit();
}

/// The same with a disk that is really full. It fills the disk of the temp dir, so it runs only in a small one of its own:
/// `unshare -rm sh -c 'mount -t tmpfs -o size=30m tmpfs /mnt && TMPDIR=/mnt <the test binary> a_really_full_disk --ignored'`.
#[test]
#[ignore = "fills the disk of the temp dir: run it in a small tmpfs"]
fn a_really_full_disk_loses_no_message_once_it_has_room() {
    use std::io::Write as _;
    // Longer than what is left of the file's last page on a full disk: a part of the first one is written, not all of it.
    let long = |name: &str| format!("{name} {}\n\nend of {name}", "word ".repeat(3_000));
    let answers = ["answer two", "answer three", "answer four"].map(long);
    let (h, file) = harness_with_session(&answers.each_ref().map(String::as_str));
    let mut term = h.spawn(&["-c"]);
    term.wait_for("first answer");
    let filler = h.cwd.join("filler");
    let mut full = fs::File::create(&filler).unwrap();
    for size in [1 << 16, 1 << 10, 1] {
        for _ in 0..4096 {
            if full.write_all(&vec![0; size]).is_err() {
                break;
            }
        }
    }
    term.type_line("prompt two");
    term.wait_for("end of answer two");
    term.wait_for("messages are kept and saved later");
    term.type_line("prompt three");
    term.wait_for("end of answer three");
    assert_eq!(lines_with(&file, "answer two"), 0, "the disk is full");
    fs::remove_file(&filler).unwrap();
    term.type_line("prompt four");
    term.wait_for("end of answer four");
    term.wait_for("The session is saved again");
    term.quit();
    for text in [
        "prompt two",
        "answer two",
        "prompt three",
        "answer three",
        "prompt four",
        "answer four",
    ] {
        assert_eq!(lines_with(&file, text), 1, "{text}");
    }
}
