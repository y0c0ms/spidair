use spidair_voice::owner::{Owner, OwnerFile};
use spidair_voice::protocol::Event;

use super::*;

fn start(utt: u64) -> Event {
    Event::SpeechStart {
        t_ms: 0,
        utt: Some(utt),
    }
}

fn end(utt: u64) -> Event {
    Event::SpeechEnd {
        t_ms: 0,
        voiced_ms: 500,
        audio_ms: 500,
        utt: Some(utt),
    }
}

fn words(utt: u64) -> Event {
    Event::Transcript {
        kind: "final".into(),
        text: "delete it".into(),
        voiced_ms: Some(500),
        alone_ms: None,
        faint: false,
        utt: Some(utt),
    }
}

#[test]
fn what_is_said_during_another_sessions_recording_never_reaches_the_conversation() {
    let mut borrowed = Borrowed::default();
    // Said and ended before the press: still this session's, though its words come during the recording.
    assert_eq!(borrowed.pass(start(1)), Some(start(1)));
    assert_eq!(borrowed.pass(end(1)), Some(end(1)));
    // Started before the recording was seen.
    assert_eq!(borrowed.pass(start(2)), Some(start(2)));
    borrowed.set(true);
    assert_eq!(borrowed.pass(words(1)), Some(words(1)));
    assert_eq!(borrowed.pass(end(2)), Some(end(2)));
    assert_eq!(borrowed.pass(start(3)), None);
    assert_eq!(borrowed.pass(end(3)), None);
    borrowed.set(false);
    // The words arrive after the key went up.
    assert!(matches!(borrowed.pass(words(2)), Some(Event::Notice { kind, utt: Some(2), .. }) if kind == "not_words"));
    assert_eq!(borrowed.pass(words(3)), None);
    assert_eq!(borrowed.pass(start(4)), Some(start(4)));
    assert_eq!(borrowed.pass(words(4)), Some(words(4)));
}

#[test]
fn a_recording_mutes_only_while_its_process_lives_and_beats() {
    let dir = tempfile::tempdir().unwrap();
    let file = OwnerFile::new(dir.path().join(BORROW_FILE));
    let now = spidair_types::ids::now_ms();
    let mut gone = std::process::Command::new("true").spawn().unwrap();
    let dead = gone.id();
    gone.wait().unwrap();
    let claim = |pid: u32, heartbeat_ms: u64| {
        let by = Owner {
            session_id: "other".into(),
            name: "other".into(),
            pid,
            heartbeat_ms,
            yields: false,
        };
        std::fs::write(file.path(), "").unwrap();
        file.claim(&by, heartbeat_ms, |_| false).unwrap();
        is_borrowed(dir.path())
    };
    let live = std::os::unix::process::parent_id();
    assert!(claim(live, now));
    assert!(!claim(live, now - 20_001), "a hung holder");
    assert!(!claim(dead, now), "a killed holder");
    assert!(!claim(std::process::id(), now), "this session's own recording");
}
