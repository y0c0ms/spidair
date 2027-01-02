//! The approval question of a destructive command, answered by voice in the real binary, in a pty (VM-74, VM-79; design
//! 10.1 to 10.3). The voice helper is a stand-in: a shell script that turns the words of a file (`say`, one utterance per
//! file) into the helper's utterance events, and reports each sentence played at once. No microphone or speaker is opened.
//! Unix only (pseudo-terminals and a shell helper).

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, MODEL, Term, wait_for_requests};

/// The command the model runs: the guard asks about removing the repository's metadata (`rm.git-metadata`). The working
/// folder is the test's own temporary repository, so accepting it is harmless.
const COMMAND: &str = "rm -rf .git";
/// The model's text after the command's result: the run went on.
const AFTER: &str = "the cache step is over";
/// The metadata folder the command would remove.
const METADATA: &str = ".git";
/// The popup's accept button: the click of the click test.
const ACCEPT_BUTTON: &str = "Accept a";

/// The stand-in helper. Its stdout: `open` gets `ready`; `speak` gets `speaking` and `played` at once. The words in
/// `<dir>/say` are one utterance, reported after it was written: its start, its end and its final transcript.
fn stand_in(dir: &Path) -> String {
    let path = dir.join("helper.sh");
    let script = format!(
        r#"#!/bin/sh
D='{0}'
START=$(date +%s%3N)
now() {{ echo $(( $(date +%s%3N) - START )); }}
( U=0
  while true; do
    if [ -f "$D/say" ]; then
      words=$(cat "$D/say"); rm -f "$D/say"
      t=$(now); U=$((U+1))
      echo "{{\"ev\":\"speech_start\",\"t_ms\":$t,\"utt\":$U}}"
      echo "{{\"ev\":\"speech_end\",\"t_ms\":$t,\"voiced_ms\":700,\"audio_ms\":700,\"utt\":$U}}"
      echo "{{\"ev\":\"transcript\",\"kind\":\"final\",\"text\":\"$words\",\"voiced_ms\":700,\"utt\":$U}}"
    fi
    sleep 0.1
  done ) &
BG=$!
trap 'kill $BG 2>/dev/null' EXIT
while IFS= read -r line; do
  case "$line" in
    *'"cmd":"open"'*) echo '{{"ev":"ready","aec":"ok","reference_state":"running"}}' ;;
    *'"cmd":"speak"'*)
      gen=$(echo "$line" | sed 's/.*"gen":\([0-9]*\).*/\1/')
      echo "{{\"ev\":\"speaking\",\"gen\":$gen,\"t_ms\":$(now),\"audio_ms\":900}}"
      echo "{{\"ev\":\"played\",\"gen\":$gen,\"t_ms\":$(now),\"reason\":\"done\"}}" ;;
    *'"cmd":"close"'*) exit 0 ;;
  esac
done
"#,
        dir.display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

/// One harness with voice on (its helper is the stand-in), the model's command, and the folder the command removes.
fn voice_run() -> (Harness, tempfile::TempDir, String) {
    let script = vec![Reply::ToolUse {
        id: "toolu_rm".into(),
        name: "bash".into(),
        input: json!({"command": COMMAND}),
        then_text: AFTER.into(),
    }];
    let h = Harness::new(script);
    let path = h.agent.join("settings.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["voice"] = json!({
        "startWithVoice": true, "sttUrl": "http://127.0.0.1:1/stt", "ttsUrl": "http://127.0.0.1:1/tts"
    });
    std::fs::write(&path, settings.to_string()).unwrap();
    assert!(h.cwd.join(METADATA).is_dir(), "the test repository has its metadata");
    let dir = tempfile::tempdir().unwrap();
    let helper = stand_in(dir.path());
    (h, dir, helper)
}

/// Starts the run in a terminal of `cols` columns: the command's question is on screen and read, then the test answers it
/// by voice or by a click.
fn ask_the_question(h: &Harness, helper: &str, cols: u16) -> Term {
    let mut term = h.spawn_sized(&[], &[("SPIDAIR_VOICE_IO", helper)], cols, 40);
    term.wait_for(MODEL);
    term.type_line("clear this folder");
    term.wait_for(ACCEPT_BUTTON);
    // the question is read; listening opens a moment after its speech ends
    // (not `wait_settled`: the dialog counts down and the timers tick, so the screen never holds still)
    thread::sleep(Duration::from_millis(1_200));
    shot(&term, "question", cols);
    term
}

/// Writes the terminal's output so far to `$VOICE_APPROVE_SHOTS/<name>-<cols>.ansi`, for the screenshots of the design
/// record (`tools/tui-smoke`'s renderer draws them). Nothing is written unless the folder is named.
fn shot(term: &Term, name: &str, cols: u16) {
    if let Some(dir) = std::env::var_os("VOICE_APPROVE_SHOTS") {
        std::fs::write(Path::new(&dir).join(format!("{name}-{cols}.ansi")), term.raw()).unwrap();
    }
}

/// Two spoken accepts: the first reads back what will happen, the second runs the command.
fn two_accepts_run_it(cols: u16) {
    let (h, dir, helper) = voice_run();
    let term = ask_the_question(&h, &helper, cols);
    say(dir.path(), "accept");
    // the first accept reads back what will happen: the second accept is the one that decides
    thread::sleep(Duration::from_millis(1_500));
    say(dir.path(), "accept");
    term.wait_for(AFTER);
    wait_for_requests(&h.mock, 2);
    shot(&term, "done", cols);
    assert!(!h.cwd.join(METADATA).exists(), "the command ran:\n{}", term.screen());
}

/// One spoken answer: the words are written for the stand-in, which reports them as an utterance.
fn say(dir: &Path, words: &str) {
    std::fs::write(dir.join("say"), words).unwrap();
}

/// Waits until the file is gone, or the test fails.
fn wait_gone(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while path.exists() {
        assert!(Instant::now() < deadline, "{} is still there", path.display());
        thread::sleep(Duration::from_millis(50));
    }
}

/// Clicks the start of the last `text` on the screen line that `line` picks, once such a line is there.
fn click(term: &mut Term, text: &str, line: impl Fn(&str) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let (row, column) = loop {
        let screen = term.screen();
        if let Some((row, found)) = screen.lines().enumerate().find(|(_, l)| line(l)) {
            break (row + 1, found[..found.rfind(text).unwrap()].chars().count() + 1);
        }
        assert!(Instant::now() < deadline, "nothing to click on for {text:?}:\n{screen}");
        thread::sleep(Duration::from_millis(50));
    };
    term.send(format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m").as_bytes());
}

#[test]
fn two_spoken_accepts_run_a_destructive_command() {
    two_accepts_run_it(120);
}

#[test]
fn two_spoken_accepts_run_it_on_a_narrow_screen() {
    two_accepts_run_it(60);
}

#[test]
fn a_spoken_reject_does_not_run_the_command() {
    let (h, dir, helper) = voice_run();
    let term = ask_the_question(&h, &helper, 120);
    say(dir.path(), "reject");
    term.wait_for(AFTER);
    wait_for_requests(&h.mock, 2);
    assert!(
        h.cwd.join(METADATA).is_dir(),
        "the command was not run:\n{}",
        term.screen()
    );
}

#[test]
fn a_click_on_the_dialog_runs_the_command_and_stops_the_voice_question() {
    let (h, _dir, helper) = voice_run();
    let mut term = ask_the_question(&h, &helper, 120);
    click(&mut term, ACCEPT_BUTTON, |l| l.contains(ACCEPT_BUTTON));
    term.wait_for(AFTER);
    shot(&term, "clicked", 120);
    wait_gone(&h.cwd.join(METADATA));
}
