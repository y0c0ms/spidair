//! What the host shows for the helper's events, and which of them turn voice off.

use super::talk::{Manners, Talk};
use super::*;
use spidair_tui::voice::strip::VoiceStrip;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

/// A voice session whose helper takes every command and says nothing; what it shows comes out of the receiver.
fn session() -> (Live, UnboundedReceiver<UiRequest>) {
    struct Never;
    impl spidair_types::Provider for Never {
        fn stream(
            &self,
            _req: spidair_types::StreamRequest,
            _cancel: spidair_types::CancelToken,
        ) -> tokio::sync::mpsc::Receiver<AssistantEvent> {
            tokio::sync::mpsc::channel(1).1
        }
    }
    let mut child = Process::new("sh")
        .args(["-c", "cat > /dev/null"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let (ui, shown) = unbounded_channel();
    // The hold on the microphone, in a folder of its own that nothing renews.
    let dir = tempfile::tempdir().unwrap();
    let live = Live {
        id: 1,
        helper: Helper { child, stdin },
        link: Link {
            ui,
            agent: Agent::new(spidair_agent::AgentConfig::new(
                Arc::new(Never),
                spidair_types::Model::default(),
            )),
            commands: unbounded_channel().0.downgrade(),
        },
        voice: "v".into(),
        speed: 1.0,
        talk: Talk::new(Manners {
            acknowledge: false,
            progress_every: Duration::from_secs(30),
            interrupts: true,
        }),
        speech_end: None,
        note_queued: false,
        config: VoiceConfig {
            acknowledge: false,
            ..VoiceConfig::default()
        },
        agent_dir: dir.path().to_path_buf(),
        settings_seen: None,
        looked: Instant::now(),
        hold: Arc::new(Hold::take(dir.path(), "test".into(), 1).unwrap()),
        hold_id: None,
    };
    (live, shown)
}

/// The events shown since the last call.
fn shown(from: &mut UnboundedReceiver<UiRequest>) -> Vec<SpeechEvent> {
    std::iter::from_fn(|| from.try_recv().ok())
        .filter_map(|request| match request {
            UiRequest::Voice(event) => Some(event),
            _ => None,
        })
        .collect()
}

fn fault(kind: &str) -> Event {
    Event::Error {
        kind: kind.into(),
        detail: String::new(),
    }
}

/// What the helper says of the mic and of the phrases decides what counts as an echo and what is said at once.
#[tokio::test]
async fn the_notices_of_the_helper_reach_the_conversation() {
    let (mut live, mut ui) = session();
    let notice = |kind: &str, detail: &str| Event::Notice {
        kind: kind.into(),
        detail: detail.into(),
    };
    assert_eq!(live.talk.told(), (false, 0));
    live.apply(notice("output", "Desk: speakers, echo canceller on"));
    live.apply(notice("phrase_ready", "Checking."));
    assert_eq!((live.talk.told(), shown(&mut ui)), ((true, 1), vec![]));
    live.apply(notice("half_duplex", "the mic is closed"));
    assert_eq!(live.talk.told(), (false, 1));
    assert_eq!(shown(&mut ui), [SpeechEvent::Note("the mic is closed".into())]);
    live.apply(notice("not_spoken", "not spoken"));
    assert_eq!(shown(&mut ui), [SpeechEvent::Notice("not spoken".into())]);
    live.close();
}

#[tokio::test]
async fn each_fault_of_the_helper_is_said_in_its_own_words_and_voice_goes_on() {
    let (mut live, mut ui) = session();
    let notice = |text: &str| SpeechEvent::Notice(text.to_owned());
    for (kind, said) in [
        ("stt_down", notice(TRANSCRIPTION_DOWN)),
        ("stt_lost", notice(TRANSCRIPTION_LOST)),
        ("tts_down", notice(SPEECH_DOWN)),
        ("no_output", notice(NO_SPEAKER)),
        ("source_stalled", SpeechEvent::NotHearing(MIC_STOPPED.to_owned())),
        ("something_new", notice(HELPER_ERROR)),
    ] {
        assert!(!live.apply(fault(kind)), "{kind}: voice stays on");
        assert_eq!(shown(&mut ui), [said], "{kind}");
    }
    live.close();
}

/// Before anything was said the mic goes on; a refused recording means that nothing new is heard.
#[tokio::test]
async fn a_refused_recording_is_said_as_not_hearing_until_the_service_or_the_mic_is_back() {
    let (mut live, mut ui) = session();
    live.apply(Event::SpeechEnd {
        t_ms: 3000,
        voiced_ms: 2000,
        audio_ms: 2500,
    });
    shown(&mut ui);
    assert!(!live.apply(fault("stt_down")));
    assert_eq!(
        shown(&mut ui),
        [SpeechEvent::NotHearing(TRANSCRIPTION_WAITS.to_owned())]
    );
    for kind in ["stt_up", "mic_back"] {
        let back = Event::Notice {
            kind: kind.into(),
            detail: String::new(),
        };
        assert!(!live.apply(back));
        assert_eq!(shown(&mut ui), [SpeechEvent::Recovered], "{kind}");
    }
    live.close();
}

#[tokio::test]
async fn with_no_microphone_or_no_speech_detector_voice_turns_off_and_says_why() {
    for (kind, why) in [("no_input", NO_MIC), ("vad_unavailable", DETECTOR_DOWN)] {
        let (mut live, mut ui) = session();
        assert!(live.apply(fault(kind)), "{kind}: voice is off");
        assert_eq!(
            shown(&mut ui),
            [SpeechEvent::Power(false), SpeechEvent::Notice(why.to_owned())]
        );
        live.close();
    }
}

/// The length of the text's own utterance counts, not that of a cough that ended before the text came.
#[tokio::test]
async fn a_final_is_judged_by_the_length_that_comes_with_it() {
    let (mut live, mut ui) = session();
    live.apply(Event::SpeechEnd {
        t_ms: 5000,
        voiced_ms: 150,
        audio_ms: 160,
    });
    assert_eq!(shown(&mut ui), [SpeechEvent::NotWords], "the cough");
    let transcript = |kind: &str, text: &str, voiced_ms| Event::Transcript {
        kind: kind.into(),
        text: text.into(),
        voiced_ms,
        alone_ms: None,
        faint: false,
        heard: Vec::new(),
    };
    live.apply(transcript("final", "Run the tests again.", Some(3000)));
    let heard = SpeechEvent::Heard("Run the tests again.".into());
    assert_eq!(shown(&mut ui), [heard.clone(), SpeechEvent::Thinking]);
    live.apply(transcript("final", "Run the tests again.", Some(150)));
    assert_eq!(shown(&mut ui), [SpeechEvent::NotWords], "too short for that text");
    live.apply(transcript("final", "Run the tests again.", None));
    assert_eq!(
        shown(&mut ui),
        [heard, SpeechEvent::Thinking],
        "a length that is not known is not held against it"
    );
    live.apply(transcript("partial", "and then", None));
    assert_eq!(shown(&mut ui), [SpeechEvent::Partial("and then".into())]);
    live.apply(Event::Notice {
        kind: "not_words".into(),
        detail: String::new(),
    });
    assert_eq!(shown(&mut ui), [SpeechEvent::NotWords]);
    live.close();
}

#[tokio::test]
async fn the_panel_follows_the_start_and_the_end_of_a_run() {
    let (mut live, mut ui) = session();
    live.apply(Event::Transcript {
        kind: "final".into(),
        text: "Check the pods.".into(),
        voiced_ms: Some(2000),
        alone_ms: None,
        faint: false,
        heard: Vec::new(),
    });
    shown(&mut ui);
    live.agent_event(&AgentEvent::AgentStart);
    assert_eq!(shown(&mut ui), [SpeechEvent::Thinking]);
    live.agent_event(&AgentEvent::AgentEnd { messages: Vec::new() });
    assert_eq!(shown(&mut ui), [SpeechEvent::AgentIdle]);
    live.close();
}

/// Review of 3e2540f96: the notice with the original was sent before the words, and the words' own event cleared it at
/// once. The panel keeps what was heard beside the words for as long as it shows them.
#[tokio::test]
async fn the_panel_keeps_the_original_of_a_corrected_final() {
    let (mut live, mut ui) = session();
    live.apply(Event::Transcript {
        kind: "final".into(),
        text: "Check the sesync bridge.".into(),
        voiced_ms: Some(2000),
        alone_ms: None,
        faint: false,
        heard: vec!["Sessing".into()],
    });
    let mut strip = VoiceStrip::new();
    strip.apply(SpeechEvent::Power(true), Instant::now());
    for event in shown(&mut ui) {
        strip.apply(event, Instant::now());
    }
    let said = strip.said().unwrap_or_default();
    assert!(said.starts_with("Check the sesync bridge."), "{said}");
    assert!(said.contains("Sessing"), "{said}");
    live.close();
}

/// The same for hold to speak: the report carried the corrected words alone.
#[tokio::test]
async fn hold_to_speak_tells_the_original_of_a_corrected_recording() {
    let (mut live, mut ui) = session();
    live.hold_id = Some(1);
    live.apply(Event::Dictation {
        event: Box::new(Event::Transcript {
            kind: "final".into(),
            text: "Check the sesync bridge.".into(),
            voiced_ms: Some(2000),
            alone_ms: None,
            faint: false,
            heard: vec!["Sessing".into()],
        }),
    });
    let reports = format!("{:?}", std::iter::from_fn(|| ui.try_recv().ok()).collect::<Vec<_>>());
    assert!(reports.contains("Sessing"), "{reports}");
    live.close();
}

/// What the panel says the user said, after the host was told these `(text, heard)` finals.
fn said_after(events: Vec<Event>) -> String {
    let (mut live, mut ui) = session();
    for event in events {
        live.apply(event);
    }
    let mut strip = VoiceStrip::new();
    strip.apply(SpeechEvent::Power(true), Instant::now());
    for event in shown(&mut ui) {
        strip.apply(event, Instant::now());
    }
    live.close();
    strip.said().unwrap_or_default()
}

fn corrected_final(text: &str, was: &[&str], voiced_ms: u64) -> Event {
    Event::Transcript {
        kind: "final".into(),
        text: text.into(),
        voiced_ms: Some(voiced_ms),
        alone_ms: None,
        faint: false,
        heard: was.iter().map(|w| (*w).to_owned()).collect(),
    }
}

/// Second review, finding 1: a transcript of two segments came with a line break, the panel showed it on one line, and
/// the two were compared as they stood: no mark.
#[tokio::test]
async fn a_transcript_of_two_segments_keeps_its_original() {
    let said = said_after(vec![corrected_final(
        "Restart sesync.\n Then check the logs.",
        &["Sessing"],
        3000,
    )]);
    assert!(said.contains("Sessing"), "{said}");
}

/// Second review, finding 2: the mark belongs to its line through a held sentence.
#[tokio::test]
async fn a_held_sentence_keeps_the_originals_of_both_halves() {
    let first = corrected_final("Open spidair and", &["Spy der"], 2000);
    let waiting = said_after(vec![first.clone()]);
    assert!(waiting.contains("Spy der"), "while it waits: {waiting}");
    let one = said_after(vec![first.clone(), corrected_final("show the logs.", &[], 2000)]);
    assert!(one.contains("Spy der"), "{one}");
    let both = said_after(vec![first, corrected_final("restart sesync.", &["Sessing"], 2000)]);
    assert!(both.contains("Spy der") && both.contains("Sessing"), "{both}");
}

/// Second review, finding 2: noise after the words does not take their mark.
#[tokio::test]
async fn noise_after_a_corrected_final_leaves_its_mark() {
    let line = corrected_final("Restart sesync.", &["Sessing"], 2000);
    let partial = Event::Transcript {
        kind: "partial".into(),
        text: "uh".into(),
        voiced_ms: None,
        alone_ms: None,
        faint: false,
        heard: Vec::new(),
    };
    let noise = Event::Notice {
        kind: "not_words".into(),
        detail: String::new(),
    };
    let after_noise = said_after(vec![line.clone(), partial, noise]);
    assert!(after_noise.contains("Sessing"), "{after_noise}");
    // A final that is dropped as noise, corrected or not.
    let dropped = said_after(vec![line, corrected_final("Thank you.", &["yu"], 100)]);
    assert!(dropped.contains("Sessing") && !dropped.contains("yu"), "{dropped}");
}

/// Second review, finding 4: two corrections far apart put the whole stretch between them into the sign's title.
#[tokio::test]
async fn hold_to_speak_names_each_original_and_not_what_lies_between() {
    let (mut live, mut ui) = session();
    live.hold_id = Some(1);
    live.apply(Event::Dictation {
        event: Box::new(corrected_final(
            "Restart sesync and after that open spidair.",
            &["Sessing", "Spy der"],
            3000,
        )),
    });
    let reports = format!("{:?}", std::iter::from_fn(|| ui.try_recv().ok()).collect::<Vec<_>>());
    let title = reports
        .split("Corrected(")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .unwrap_or_default();
    assert!(
        title.contains("Sessing") && title.contains("Spy der") && !title.contains("after that"),
        "{reports}"
    );
    live.close();
}

/// A provider whose answer never comes: the run it starts stays active.
#[derive(Default)]
struct Hanging(Mutex<Vec<tokio::sync::mpsc::Sender<AssistantEvent>>>);

impl spidair_types::Provider for Hanging {
    fn stream(
        &self,
        _req: spidair_types::StreamRequest,
        _cancel: spidair_types::CancelToken,
    ) -> tokio::sync::mpsc::Receiver<AssistantEvent> {
        let (held, answer) = tokio::sync::mpsc::channel(1);
        self.0.lock().unwrap().push(held);
        answer
    }
}

fn say(live: &mut Live, words: &str) {
    live.apply(Event::Transcript {
        kind: "final".into(),
        text: words.into(),
        voiced_ms: Some(2000),
        alone_ms: None,
        faint: false,
        heard: Vec::new(),
    });
}

#[tokio::test]
async fn a_spoken_command_is_carried_out_and_never_reaches_the_agent() {
    let (mut live, mut ui) = session();
    let (commands, mut sent) = unbounded_channel();
    live.link.commands = commands.downgrade();
    say(&mut live, "Stop.");
    assert_eq!(
        shown(&mut ui)[1..],
        [SpeechEvent::Notice("Nothing to stop.".to_owned())]
    );
    say(&mut live, "Faster.");
    assert_eq!(shown(&mut ui)[1..], [SpeechEvent::Speed(panel_speed(1.25))]);
    assert!((live.speed - 1.25).abs() < f64::EPSILON, "{}", live.speed);
    say(&mut live, "What are you doing?");
    assert!(
        live.talk.run_state(false, 1.0, Instant::now()).speech_playing,
        "the status sentence is being said"
    );
    say(&mut live, "Be quiet.");
    assert!(!live.talk.run_state(false, 1.0, Instant::now()).speech_playing);
    // The progress words are set, and the voice says so.
    for (words, every) in [("Work quietly.", None), ("Every minute.", Some(60))] {
        say(&mut live, words);
        assert!(
            live.talk.run_state(false, 1.0, Instant::now()).speech_playing,
            "{words}: it answers"
        );
        assert_eq!(live.talk.asked_every(), every, "{words}");
    }
    say(&mut live, "Show files.");
    let opened = std::iter::from_fn(|| ui.try_recv().ok()).find_map(|request| match request {
        UiRequest::OpenView { name, by_operator, .. } => Some((name, by_operator)),
        _ => None,
    });
    assert_eq!(opened, Some(("files".to_owned(), true)));
    assert!(sent.try_recv().is_err(), "nothing went to the agent");
    live.close();
}

/// "cancel that" while a run goes aborts it; a tool that ran and ended is no longer what the run is doing.
#[tokio::test]
async fn a_spoken_cancel_aborts_the_run_and_the_status_follows_the_tool() {
    let (mut live, mut ui) = session();
    let (commands, mut sent) = unbounded_channel();
    live.link.commands = commands.downgrade();
    live.link.agent = Agent::new(spidair_agent::AgentConfig::new(
        Arc::new(Hanging::default()),
        spidair_types::Model::default(),
    ));
    let agent = live.link.agent.clone();
    tokio::spawn(async move { agent.prompt(spidair_types::UserMessage::new("go")).await });
    while live.link.agent.is_idle() {
        tokio::task::yield_now().await;
    }
    let now = Instant::now();
    live.agent_event(&AgentEvent::ToolExecutionStart {
        tool_call_id: "c".into(),
        tool_name: "bash".into(),
        args: serde_json::json!({}),
    });
    assert_eq!(
        live.talk.run_state(true, 1.0, now).current_tool.as_deref(),
        Some("bash")
    );
    live.agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "c".into(),
        tool_name: "bash".into(),
        result: spidair_types::ToolOutput::text("done"),
        duration_ms: None,
    });
    assert_eq!(live.talk.run_state(true, 1.0, now).current_tool, None);
    say(&mut live, "Cancel that.");
    assert_eq!(sent.try_recv().ok(), Some(AppCommand::Abort));
    shown(&mut ui);
    live.close();
}

#[tokio::test]
async fn words_that_are_no_command_go_to_the_agent_as_a_spoken_prompt() {
    let (mut live, _ui) = session();
    let (commands, mut sent) = unbounded_channel();
    live.link.commands = commands.downgrade();
    say(&mut live, "Check the pods.");
    let Some(AppCommand::Prompt(prompt)) = sent.try_recv().ok() else {
        panic!("the words are a prompt");
    };
    assert!(prompt.ends_with("[voice] Check the pods."), "{prompt}");
    live.close();
}

/// A helper that does not exit when told to is killed and waited for: no process is left behind, and no zombie.
#[cfg(target_os = "linux")]
#[test]
fn a_helper_that_does_not_exit_is_killed_and_reaped() {
    let child = Process::new("sleep").arg("60").spawn().unwrap();
    let there = PathBuf::from(format!("/proc/{}", child.id()));
    reap(child, true, None);
    let begun = Instant::now();
    while there.exists() {
        assert!(begun.elapsed() < CLOSE_GRACE + Duration::from_secs(20), "still there");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A reaper that cannot get a thread of its own still kills and waits for the helper on the calling thread, and only
/// then gives the microphone hold back.
#[cfg(target_os = "linux")]
#[test]
fn a_reaper_without_a_thread_still_ends_the_helper() {
    let child = Process::new("sleep").arg("60").spawn().unwrap();
    let there = PathBuf::from(format!("/proc/{}", child.id()));
    FAIL_NEXT_SPAWN.with(|fail| fail.set(true));
    reap(child, true, None);
    assert!(!there.exists(), "the helper {} is still there", there.display());
}

/// A voice session whose thread cannot be started turns voice off with a notice instead of staying on without it.
#[cfg(unix)]
#[test]
fn a_voice_session_without_its_thread_turns_off_with_a_notice() {
    use std::os::unix::fs::PermissionsExt;
    struct Never;
    impl spidair_types::Provider for Never {
        fn stream(
            &self,
            _req: spidair_types::StreamRequest,
            _cancel: spidair_types::CancelToken,
        ) -> tokio::sync::mpsc::Receiver<AssistantEvent> {
            tokio::sync::mpsc::channel(1).1
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("helper.sh");
    std::fs::write(&script, "#!/bin/sh\ncat > /dev/null\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (ui, mut requests) = unbounded_channel();
    let voice = Arc::new(Voice {
        helper: Some(script),
        ..Voice::default()
    });
    let link = Link {
        ui,
        agent: Agent::new(spidair_agent::AgentConfig::new(
            Arc::new(Never),
            spidair_types::Model::default(),
        )),
        commands: unbounded_channel().0.downgrade(),
    };
    let config = VoiceConfig {
        stt_url: Some("https://stt.test".into()),
        tts_url: Some("https://tts.test".into()),
        ..VoiceConfig::default()
    };
    FAIL_NEXT_SPAWN.with(|fail| fail.set(true));
    voice.start(link, &config, dir.path(), "test".into());
    assert!(voice.lock().is_none(), "voice stayed on without its threads");
    let events: Vec<SpeechEvent> = std::iter::from_fn(|| requests.try_recv().ok())
        .filter_map(|request| match request {
            UiRequest::Voice(event) => Some(event),
            _ => None,
        })
        .collect();
    assert!(
        events.iter().any(|event| matches!(event, SpeechEvent::Power(false))),
        "{events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, SpeechEvent::Notice(text) if text == VOICE_NO_THREAD)),
        "{events:?}"
    );
}

/// The microphone hold is released only once the helper has exited, so another session cannot take it while the old
/// helper still holds the device.
#[cfg(target_os = "linux")]
#[test]
fn the_hold_of_a_closed_helper_is_released_after_it_exits() {
    let dir = tempfile::tempdir().unwrap();
    let child = Process::new("sleep").arg("60").spawn().unwrap();
    let hold = Arc::new(Hold::take(dir.path(), "test".into(), 1).unwrap());
    let owner = dir.path().join("voice-owner.json");
    assert!(owner.exists(), "the hold file is there");
    reap(child, true, Some(hold));
    assert!(owner.exists(), "the hold was released while the helper still runs");
    let begun = Instant::now();
    while owner.exists() {
        assert!(
            begun.elapsed() < CLOSE_GRACE + Duration::from_secs(20),
            "the hold is not released"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
/// A helper that exits at once does not keep the hold for the grace period.
#[cfg(target_os = "linux")]
#[test]
fn a_helper_that_exits_at_once_gives_the_hold_back_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let child = Process::new("true").spawn().unwrap();
    let hold = Arc::new(Hold::take(dir.path(), "test".into(), 1).unwrap());
    let owner = dir.path().join("voice-owner.json");
    let begun = Instant::now();
    reap(child, true, Some(hold));
    while owner.exists() {
        assert!(begun.elapsed() < CLOSE_GRACE, "the hold was kept for the grace period");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A helper that does not exit is given the grace period before it is killed.
#[cfg(target_os = "linux")]
#[test]
fn a_reaper_gives_a_helper_the_grace_before_killing_it() {
    let dir = tempfile::tempdir().unwrap();
    let child = Process::new("sleep").arg("60").spawn().unwrap();
    let there = PathBuf::from(format!("/proc/{}", child.id()));
    reap(child, true, None);
    std::thread::sleep(Duration::from_millis(500));
    assert!(there.exists(), "the helper was killed before the grace period");
    let begun = Instant::now();
    while there.exists() {
        assert!(begun.elapsed() < CLOSE_GRACE + Duration::from_secs(10), "still there");
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = dir;
}

/// The operator, 28 December 2026: a podcast in his browser was sent as his prompts.
#[tokio::test]
async fn other_audio_is_said_and_never_sent() {
    let (mut live, mut ui) = session();
    let (commands, mut sent) = unbounded_channel();
    live.link.commands = commands.downgrade();
    live.apply(Event::Notice {
        kind: "other_audio".into(),
        detail: "another program played it".into(),
    });
    let told = shown(&mut ui);
    assert!(told.contains(&SpeechEvent::NotWords) && told.contains(&SpeechEvent::Notice(OTHER_AUDIO.to_owned())));
    assert!(sent.try_recv().is_err());
    live.close();
}
