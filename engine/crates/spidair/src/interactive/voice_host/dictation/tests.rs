use std::path::Path;
use std::time::Duration;

use spidair_tui::voice::hold::{Ask, News, Report, Trouble};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::super::Voice;
use super::*;

/// A helper that logs its commands to `got`, sends the lines of `says` once it is opened, and then goes on until its
/// input ends.
fn fake(dir: &Path, says: &[&str]) -> Arc<Voice> {
    use std::os::unix::fs::PermissionsExt as _;
    let script = dir.join("helper.sh");
    let says = says.join("'\necho '");
    let says = if says.is_empty() {
        says
    } else {
        format!("echo '{says}'\n")
    };
    let text = format!(
        "#!/bin/sh\nread open; echo \"$open\" >> '{0}/got'\n{says}cat >> '{0}/got'\necho gone >> '{0}/got'\n",
        dir.display()
    );
    std::fs::write(&script, text).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    Arc::new(Voice {
        helper: Some(script),
        ..Voice::default()
    })
}

fn desk(dir: &Path, voice: &Voice) -> UnboundedReceiver<UiRequest> {
    let (ui, shown) = unbounded_channel();
    voice.set_desk(Desk {
        ui,
        agent_dir: dir.to_owned(),
        name: "here".into(),
    });
    shown
}

fn settings(dir: &Path, voice: &serde_json::Value) {
    let root = serde_json::json!({ "voice": voice });
    std::fs::write(dir.join("settings.json"), root.to_string()).unwrap();
}

async fn next(shown: &mut UnboundedReceiver<UiRequest>) -> Report {
    let request = tokio::time::timeout(Duration::from_secs(10), shown.recv()).await;
    match request.unwrap().unwrap() {
        UiRequest::Hold(report) => report,
        other => panic!("{other:?}"),
    }
}

/// The helper's commands once it is gone.
async fn commands(dir: &Path) -> Vec<String> {
    for _ in 0..500 {
        let got = std::fs::read_to_string(dir.join("got")).unwrap_or_default();
        if got.ends_with("gone\n") {
            return got.lines().map(str::to_owned).collect();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the helper is still there");
}

#[tokio::test]
async fn a_recording_has_a_helper_of_its_own_that_is_gone_with_its_words() {
    let dir = tempfile::tempdir().unwrap();
    // No voice.ttsUrl: nothing is read aloud, so none is needed.
    settings(
        dir.path(),
        &serde_json::json!({"sttUrl": "http://127.0.0.1:1", "sttModel": "whisper", "sttFallbackUrl": "http://127.0.0.1:2"}),
    );
    let voice = fake(
        dir.path(),
        &[
            r#"{"ev":"dictation","event":{"ev":"level","level":40,"ms":32}}"#,
            r#"{"ev":"dictation","event":{"ev":"transcript","kind":"partial","text":"check"}}"#,
            r#"{"ev":"dictation","event":{"ev":"transcript","kind":"final","text":"check the pods"}}"#,
            r#"{"ev":"dictation","event":{"ev":"transcript","kind":"final","text":"twice"}}"#,
        ],
    );
    let mut shown = desk(dir.path(), &voice);
    assert!(voice.at_once(VoiceCommand::Hold(Ask::Start(7))).is_none());
    let news = [
        News::Level { level: 40, ms: 32 },
        News::Live("check".into()),
        News::Done("check the pods".into()),
    ];
    for news in news {
        assert_eq!(next(&mut shown).await, Report { id: 7, news });
    }
    let got = commands(dir.path()).await;
    let open: serde_json::Value = serde_json::from_str(&got[0]).unwrap();
    assert_eq!(open["mode"], "dictation");
    assert_eq!(
        (&open["stt_url"], &open["stt_model"], &open["stt_fallback_url"]),
        (
            &"http://127.0.0.1:1".into(),
            &"whisper".into(),
            &"http://127.0.0.1:2".into()
        )
    );
    assert!(open["tts_url"].is_null() && open["phrase_dir"].is_null(), "{open}");
    assert!(got[1].contains("close"), "{got:?}");
    assert!(voice.dictation().is_none() && voice.lock().is_none());
    assert!(shown.try_recv().is_err(), "nothing after the words");
    let owner = dir.path().join("voice-owner.json");
    let begun = Instant::now();
    while owner.exists() {
        assert!(
            begun.elapsed() < Duration::from_secs(10),
            "the microphone is given back"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[tokio::test]
async fn letting_go_is_told_and_esc_ends_the_helper_without_a_word() {
    let dir = tempfile::tempdir().unwrap();
    settings(dir.path(), &serde_json::json!({"sttUrl": "http://127.0.0.1:1"}));
    let voice = fake(
        dir.path(),
        &[r#"{"ev":"dictation","event":{"ev":"level","level":1,"ms":32}}"#],
    );
    let mut shown = desk(dir.path(), &voice);
    voice.hold(Ask::Start(1));
    next(&mut shown).await;
    voice.hold(Ask::Finish);
    voice.hold(Ask::Cancel);
    let got = commands(dir.path()).await;
    assert!(got[1].contains("dictate") && got[1].contains("false"), "{got:?}");
    assert!(got[2].contains("close"));
    assert!(shown.try_recv().is_err());
}

#[tokio::test]
async fn why_it_cannot_record_is_said() {
    let dir = tempfile::tempdir().unwrap();
    let voice = fake(dir.path(), &[]);
    let mut shown = desk(dir.path(), &voice);
    settings(dir.path(), &serde_json::json!({}));
    voice.hold(Ask::Start(1));
    let other = |text: &str| News::Nothing(Trouble::Other(text.into()));
    assert_eq!(next(&mut shown).await.news, other(NO_SERVER));

    settings(dir.path(), &serde_json::json!({"sttUrl": "http://127.0.0.1:1"}));
    let gone = Arc::new(Voice {
        helper: Some("/bin/true".into()),
        ..Voice::default()
    });
    let mut shown = desk(dir.path(), &gone);
    gone.hold(Ask::Start(3));
    assert_eq!(next(&mut shown).await.news, other(STOPPED));
    assert!(!dir.path().join("got").exists(), "the first helper was never started");
}

/// A live owner file of another session, as a build that mutes for a recording writes it (`yields`) or an earlier one.
fn other_has_the_microphone(dir: &Path, yields: bool) -> String {
    let owner = serde_json::json!({
        "session_id": "them", "name": "my-workspace", "yields": yields,
        "pid": std::os::unix::process::parent_id(), "heartbeat_ms": spidair_types::ids::now_ms(),
    })
    .to_string();
    std::fs::write(dir.join("voice-owner.json"), &owner).unwrap();
    owner
}

#[tokio::test]
async fn a_session_with_voice_on_that_cannot_mute_keeps_the_microphone_and_the_refusal_names_it() {
    let dir = tempfile::tempdir().unwrap();
    settings(dir.path(), &serde_json::json!({"sttUrl": "http://127.0.0.1:1"}));
    other_has_the_microphone(dir.path(), false);
    let voice = fake(dir.path(), &[]);
    let mut shown = desk(dir.path(), &voice);
    voice.hold(Ask::Start(3));
    let why = Trouble::MicTaken("my-workspace".into());
    assert_eq!(next(&mut shown).await.news, News::Nothing(why.clone()));
    assert_eq!(
        why.words(),
        (
            "Session my-workspace is using the microphone".to_owned(),
            "Turn voice off there (Alt+V), then hold again."
        )
    );
    assert!(!dir.path().join("got").exists(), "no helper was started");
}

#[tokio::test]
async fn a_session_with_voice_on_lends_the_microphone_until_the_key_is_up() {
    let dir = tempfile::tempdir().unwrap();
    settings(dir.path(), &serde_json::json!({"sttUrl": "http://127.0.0.1:1"}));
    let owner = other_has_the_microphone(dir.path(), true);
    let voice = fake(
        dir.path(),
        &[r#"{"ev":"dictation","event":{"ev":"level","level":1,"ms":32}}"#],
    );
    let mut shown = desk(dir.path(), &voice);
    voice.hold(Ask::Start(1));
    assert!(matches!(next(&mut shown).await.news, News::Level { .. }));
    let claim = dir.path().join("voice-borrow.json");
    assert!(claim.exists(), "the other session is told to mute");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("voice-owner.json")).unwrap(),
        owner
    );
    voice.hold(Ask::Finish);
    let begun = Instant::now();
    while claim.exists() {
        assert!(begun.elapsed() < Duration::from_secs(10), "it listens again");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(voice.dictation().is_some(), "the words are still to come");
    voice.hold(Ask::Cancel);
}

#[test]
fn every_event_of_a_recording_has_its_news() {
    let of = |line: &str| news_of(decode_event(line).unwrap());
    let notice = |kind: &str, detail: &str| of(&format!(r#"{{"ev":"notice","kind":"{kind}","detail":"{detail}"}}"#));
    let error = |kind: &str| of(&format!(r#"{{"ev":"error","kind":"{kind}","detail":"d"}}"#));
    assert_eq!(
        notice("hearing", "no_sound"),
        Some(News::Hearing(Some(Trouble::NoSound)))
    );
    assert_eq!(notice("hearing", "quiet"), Some(News::Hearing(Some(Trouble::Quiet))));
    assert_eq!(notice("hearing", "ok"), Some(News::Hearing(None)));
    assert_eq!(notice("ended", "longest"), Some(News::Ended(Trouble::TooLong)));
    assert_eq!(notice("ended", "mic"), Some(News::Ended(Trouble::MicrophoneStopped)));
    assert_eq!(notice("nothing", "no_sound"), Some(News::Nothing(Trouble::NoSound)));
    assert_eq!(notice("nothing", "quiet"), Some(News::Nothing(Trouble::Quiet)));
    assert_eq!(notice("nothing", "no_words"), Some(News::Nothing(Trouble::NoWords)));
    assert_eq!(notice("stt_waits", "x"), Some(News::Waits));
    assert_eq!(notice("stt_fallback", "x"), None);
    assert_eq!(error("no_input"), Some(News::Nothing(Trouble::NoMicrophone)));
    assert_eq!(error("stt_down"), Some(News::Nothing(Trouble::ServiceDown)));
    assert_eq!(error("stt_lost"), Some(News::Nothing(Trouble::NotWritten)));
    assert_eq!(error("protocol"), None);
}

#[test]
fn the_button_needs_a_speech_server() {
    let with = VoiceConfig {
        stt_url: Some("http://127.0.0.1:1".into()),
        ..VoiceConfig::default()
    };
    assert!(ready(Some(&with)));
    assert!(!ready(Some(&VoiceConfig::default())) && !ready(None));
}

#[test]
fn the_hold_on_the_microphone_is_renewed_every_five_seconds() {
    let last = Instant::now();
    assert!(!beat_is_due(last, last + Duration::from_millis(4999)));
    assert!(beat_is_due(last, last + Duration::from_secs(5)));
}

#[test]
fn the_owner_file_of_voice_mode_says_that_it_mutes_for_a_recording() {
    let dir = tempfile::tempdir().unwrap();
    let _hold = Hold::take(dir.path(), "here".into(), 1).unwrap();
    let owner = spidair_voice::owner::OwnerFile::new(dir.path().join("voice-owner.json"))
        .holder()
        .unwrap();
    assert!(owner.is_some_and(|owner| owner.yields));
}
