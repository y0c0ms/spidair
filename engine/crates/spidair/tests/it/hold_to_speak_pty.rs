//! Hold to speak in the real binary, in a pty: F8 down, the words, F8 up, and they stand in the prompt; Esc throws them
//! away; a helper runs only in between. The helper is a stand-in, so no microphone is opened.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::interactive_pty::{Harness, KEY_RELEASES, MODEL};

const F8_DOWN: &[u8] = b"\x1b[19~";
const F8_UP: &[u8] = b"\x1b[19;1:3~";

/// A helper that says it records, and has the words once the key is up. `running` is there as long as it is.
fn stand_in(dir: &Path) -> String {
    let path = dir.join("helper.sh");
    let script = format!(
        r#"#!/bin/sh
echo $$ > '{0}/running'
trap "rm -f '{0}/running'" EXIT
while read -r line; do
  case "$line" in
    *'"mode":"dictation"'*) echo '{{"ev":"dictation","event":{{"ev":"level","level":70,"ms":1000}}}}' ;;
    *'"down":false'*) echo '{{"ev":"dictation","event":{{"ev":"transcript","kind":"final","text":"check the pods"}}}}' ;;
    *close*) exit 0 ;;
  esac
done
"#,
        dir.display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

fn gone(dir: &Path) {
    let end = Instant::now() + Duration::from_secs(10);
    while dir.join("running").exists() {
        assert!(Instant::now() < end, "the helper is still there");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn f8_held_puts_the_words_into_the_prompt_and_esc_throws_them_away() {
    let h = Harness::new(Vec::new());
    let settings = serde_json::json!({
        "defaultProvider": "anthropic", "defaultModel": MODEL, "voice": {"sttUrl": "http://127.0.0.1:9"}
    });
    std::fs::write(h.agent.join("settings.json"), settings.to_string()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let helper = stand_in(dir.path());
    let mut term = h.spawn_with(&[], &[("SPIDAIR_VOICE_IO", &helper), (KEY_RELEASES, "1")]);
    term.wait_for(MODEL);
    term.type_text("please");
    assert!(!dir.path().join("running").exists(), "nothing runs before the key");
    // The terminal is asked for a key's release: with the flags, or added to them when the settings are read later.
    let raw = term.raw();
    assert!(
        raw.contains("\x1b[>3u") || (raw.contains("\x1b[>1u") && raw.contains("\x1b[=2;2u")),
        "{raw:?}"
    );

    term.send(F8_DOWN);
    term.wait_for("Listening  0:01");
    assert!(dir.path().join("running").exists());
    // Another session that wants the microphone is told who has it: the session's folder.
    let owner = std::fs::read_to_string(h.agent.join("voice-borrow.json")).unwrap();
    let folder = h.cwd.file_name().unwrap().to_string_lossy();
    assert!(owner.contains(&format!("\"{folder}\"")), "{owner}");
    std::thread::sleep(Duration::from_millis(400));
    term.send(F8_UP);
    term.wait_for("please [TRANSCRIBED] check the pods");
    gone(dir.path());
    assert!(!term.screen().contains("Listening"));

    term.send(F8_DOWN);
    // The terminal has reported a release by now.
    term.wait_for("Let go of F8 to finish");
    term.send(b"\x1b");
    term.wait_until_gone("Listening");
    gone(dir.path());
    term.send(F8_UP);
    assert_eq!(term.screen().matches("check the pods").count(), 1);
    assert!(h.mock.requests().is_empty(), "nothing was sent to the model");
    term.quit();
}
