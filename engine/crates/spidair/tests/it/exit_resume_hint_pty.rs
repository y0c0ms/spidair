//! The resume line on the normal screen after the TUI quits (issue #38), in a pty against the Anthropic mock. After one
//! prompt and Ctrl+C twice, the line comes after the alternate screen is left, and the command it names opens the same
//! session. A session with no message prints nothing. Unix only (pseudo-terminals); the quoting is unit-tested in
//! `resume_hint`.

#![cfg(unix)]

use std::path::Path;
use std::thread;
use std::time::Duration;

use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, MODEL};

/// The start of the line the TUI prints after it quits.
const HINT: &str = "Resume this session: ";
/// What the TUI writes when it leaves the alternate screen.
const LEAVE_ALT_SCREEN: &str = "\x1b[?1049l";
/// The model's answer to the one prompt: the earlier conversation the resumed session must show.
const ANSWER: &str = "Hi there from the first run.";

/// The words of a command line as a POSIX shell reads the forms the hint prints: bare words, and double-quoted ones
/// where `\` escapes `$`, `` ` ``, `"` and `\`.
fn shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut in_quotes = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                word.get_or_insert_with(String::new);
            }
            '\\' if in_quotes => {
                let Some(escaped) = chars.next() else {
                    panic!("a backslash escapes a character: {line}");
                };
                assert!(
                    matches!(escaped, '$' | '`' | '"' | '\\'),
                    "the hint escapes only the characters a shell expands: {line}"
                );
                word.get_or_insert_with(String::new).push(escaped);
            }
            ' ' if !in_quotes => words.extend(word.take()),
            c => word.get_or_insert_with(String::new).push(c),
        }
    }
    words.extend(word);
    words
}

/// The resume line the TUI printed after it left the alternate screen: its text, without the line end.
fn resume_line(raw: &str) -> String {
    let left = raw
        .rfind(LEAVE_ALT_SCREEN)
        .unwrap_or_else(|| panic!("the TUI never left the alternate screen:\n{raw}"));
    let after = &raw[left..];
    let start = after
        .find(HINT)
        .unwrap_or_else(|| panic!("no resume line after the alternate screen was left:\n{raw}"));
    after[start..].split(['\r', '\n']).next().unwrap_or_default().to_owned()
}

#[test]
fn ctrl_c_twice_prints_a_resume_line_after_the_alt_screen_and_it_reopens_the_session() {
    let h = Harness::new(vec![Reply::Text(ANSWER.into())]);
    let mut first = h.spawn(&[]);
    first.wait_for(MODEL);
    first.type_line("hello");
    first.wait_for(ANSWER);
    first.quit();
    first.wait_for_raw(HINT);

    let line = resume_line(&first.raw());
    let command = line.strip_prefix(HINT).expect("the hint starts with its lead");
    assert!(
        command.starts_with("spidair --session \""),
        "the session is in the cwd the process runs in, so no cd comes first: {line}"
    );
    let words = shell_words(command);
    assert_eq!(words.len(), 3, "spidair --session <path>: {words:?}");
    assert_eq!(words[0], "spidair");
    assert_eq!(words[1], "--session");
    assert!(
        Path::new(&words[2]).extension().is_some_and(|ext| ext == "jsonl"),
        "the full session file: {}",
        words[2]
    );

    let args: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    let mut second = h.spawn(&args);
    second.wait_for(ANSWER);
    second.wait_for("hello");
    second.quit();
}

#[test]
fn a_session_with_no_message_prints_no_resume_line() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.quit();
    term.wait_for_raw(LEAVE_ALT_SCREEN);
    // The output the exit wrote after the alternate screen is read by the pump on its own thread.
    thread::sleep(Duration::from_millis(500));
    assert!(
        !term.raw().contains(HINT),
        "an empty session prints no resume line:\n{}",
        term.raw()
    );
}

#[test]
fn shell_words_reads_bare_and_escaped_double_quoted_words() {
    assert_eq!(
        shell_words(r#"spidair --session "/a b/c\$d\\e\"f.jsonl""#),
        ["spidair", "--session", r#"/a b/c$d\e"f.jsonl"#]
    );
}
