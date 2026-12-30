//! What happens between an accepted restart and the new build: the build is replaced or removed, new work starts, or the new
//! build does not start at all.

use super::*;
use crate::restart::unsent::offer_unsent;
use spidair_types::UserMessage;

/// The texts and notices the engine sent to the UI.
fn told(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> (Vec<String>, Vec<String>) {
    let (mut notices, mut editor) = (Vec::new(), Vec::new());
    while let Ok(request) = rx.try_recv() {
        match request {
            UiRequest::Notify { text, .. } => notices.push(text),
            UiRequest::Dequeued(texts) => editor.extend(texts),
            _ => {}
        }
    }
    (notices, editor)
}

/// The session file holds the entry a hand-over writes once it takes the queues.
fn queues_taken(shared: &SharedSession) -> bool {
    !carried_entries(&lock(shared)).is_empty()
}

/// The turn can end long after the check. A build that replaces the file meanwhile was started unchecked, and a removed one
/// ended the engine with the queued messages in no queue.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_build_replaced_or_removed_after_its_check_is_not_started() {
    for replaced in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "next-spidair", "echo 'spidair 0.2.0 (0001)'; exit 0");
        let (handle, shared) = attached(dir.path());
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let approver = Approver::new(dir.path(), spidair_approve::Mode::Write);
        handle.request(candidate.to_str(), None, false, Who::Operator).unwrap();
        std::fs::remove_file(&candidate).unwrap();
        if replaced {
            script(dir.path(), "next-spidair", "echo 'another build'; exit 7");
        }
        assert!(!hand_over(&handle, &ui, Some(&shared), &approver, &host()));
        let (notices, _) = told(&mut rx);
        assert!(
            notices[0].starts_with("restart cancelled: the new build changed or is gone"),
            "{notices:?}"
        );
        assert!(!queues_taken(&shared), "nothing was written");
        let agent = handle.agent.get().unwrap();
        assert!(!agent.is_stopped(), "the engine goes on");
    }
}

/// The stop before the hand-over takes time (a turn ending, a job halted): a rebuild or an install in place may replace
/// the candidate meanwhile. The hand-over checks the file again after the stop: another build that passes the same
/// preflight is handed over; one that fails it, or is gone, is not started: the engine ends with the session kept, and
/// what it took is offered back at the next start.
#[cfg(unix)]
#[tokio::test]
async fn a_build_replaced_while_the_engine_stops_is_checked_again() {
    for (change, handed_over) in [(Change::Good, true), (Change::Broken, false), (Change::Gone, false)] {
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "next-spidair", "echo 'spidair 0.2.0 (0007)'; exit 0");
        let (handle, shared) = attached(dir.path());
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let approver = Approver::new(dir.path(), spidair_approve::Mode::Write);
        handle.request(candidate.to_str(), None, true, Who::Operator).unwrap();
        assert!(hand_over(&handle, &ui, Some(&shared), &approver, &host()));
        // The stop starts with the hand-over's task: the file changes while it runs.
        replace_candidate(dir.path(), &candidate, change);
        let (handover, notices) = handover_or_stop(&mut rx).await;
        assert_eq!(handover.is_some(), handed_over, "{change:?}: {notices:?}");
        if let Some(handover) = handover {
            assert_eq!(handover.program, candidate);
            assert!(handle.failure().is_none());
        } else {
            assert!(
                notices
                    .iter()
                    .any(|text| text.contains("changed, is gone, or failed its preflight")),
                "{change:?}: {notices:?}"
            );
            assert!(
                handle
                    .failure()
                    .is_some_and(|why| why.contains("changed, is gone, or failed its preflight")),
                "{change:?}: {:?}",
                handle.failure()
            );
            assert!(
                queues_taken(&shared),
                "{change:?}: the carried state stays in the session, to be offered at the next start"
            );
        }
    }
}

/// Reads the UI requests until the hand-over starts or the engine stops: the hand-over, if one came, and the notices
/// before it.
#[cfg(unix)]
async fn handover_or_stop(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> (Option<Handover>, Vec<String>) {
    let mut notices = Vec::new();
    loop {
        match next_within(rx).await {
            UiRequest::Notify { text, .. } => notices.push(text),
            UiRequest::Stop => return (None, notices),
            UiRequest::Handover(handover) => return (Some(handover), notices),
            _ => {}
        }
    }
}

/// A candidate that is broken when the engine stops, and replaced by a good build a moment later, is waited for and
/// handed over: the check tries again, about a second apart (up to three times).
#[cfg(unix)]
#[tokio::test]
async fn a_build_that_becomes_good_while_the_engine_stops_is_waited_for_and_handed_over() {
    let dir = tempfile::tempdir().unwrap();
    let candidate = script(dir.path(), "next-spidair", "echo 'spidair 0.2.0 (0007)'; exit 0");
    let (handle, shared) = attached(dir.path());
    let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let approver = Approver::new(dir.path(), spidair_approve::Mode::Write);
    handle.request(candidate.to_str(), None, true, Who::Operator).unwrap();
    assert!(hand_over(&handle, &ui, Some(&shared), &approver, &host()));
    // The stop starts: the file is a broken build for now, and the good one is installed 200 ms later.
    script(dir.path(), "next-spidair", "echo 'another build'; exit 7");
    let parent = dir.path().to_path_buf();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        script(&parent, "next-spidair", "echo 'spidair 0.2.1 (beef)'; exit 0");
    });
    let (handover, notices) = handover_or_stop(&mut rx).await;
    let handover = handover.unwrap_or_else(|| panic!("the good build was not waited for and handed over: {notices:?}"));
    assert_eq!(handover.program, candidate);
}

/// What becomes of the candidate while the engine stops before the hand-over.
#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
enum Change {
    /// Another build is in its place, and it passes the preflight.
    Good,
    /// Another build is in its place, and it fails the preflight.
    Broken,
    /// The file is gone.
    Gone,
}

/// Replaces (or removes) `candidate` with `change` after the candidate stamp was taken.
#[cfg(unix)]
fn replace_candidate(dir: &Path, candidate: &Path, change: Change) {
    match change {
        Change::Good => {
            script(dir, "next-spidair", "echo 'spidair 0.2.1 (beef)'; exit 0");
        }
        Change::Broken => {
            script(dir, "next-spidair", "echo 'another build'; exit 7");
        }
        Change::Gone => {
            std::fs::remove_file(candidate).unwrap();
        }
    }
}

/// The check for running work ran when the restart was asked for: a job started in the rest of that turn was killed.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn work_that_starts_after_the_request_cancels_the_restart_unless_forced() {
    for force in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "next-spidair", "echo 'spidair 0.2.0 (0002)'; exit 0");
        let (handle, shared) = attached(dir.path());
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let approver = Approver::new(dir.path(), spidair_approve::Mode::Write);
        handle.request(candidate.to_str(), None, force, Who::Agent).unwrap();
        let runs = handle.runs.get().unwrap();
        let run = runs
            .add(None, "worker", "a task", 1, dir.path().to_path_buf(), None, None, false)
            .unwrap();
        assert_eq!(hand_over(&handle, &ui, Some(&shared), &approver, &host()), force);
        let (notices, _) = told(&mut rx);
        assert_eq!(notices.iter().any(|text| text.contains(&run.id)), !force, "{notices:?}");
    }
}

/// The new build did not start after the old engine had put the queues into the session: no later start read them.
#[test]
fn messages_of_a_failed_restart_come_back_to_the_editor_once() {
    let dir = tempfile::tempdir().unwrap();
    let shared: SharedSession = Arc::new(Mutex::new(session_on_disk(dir.path())));
    let agent = Agent::new(spidair_agent::AgentConfig::new(
        Arc::new(Silent),
        spidair_types::Model::default(),
    ));
    agent.steer(UserMessage::new("a steer"));
    agent.follow_up(UserMessage::new("a follow-up"));
    write_carried(&shared, "aaaa", &host(), &agent, None).unwrap();
    let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
    offer_unsent(&shared, &ui);
    let (notices, editor) = told(&mut rx);
    assert_eq!(editor, ["a steer", "a follow-up"]);
    assert!(notices[0].starts_with("The last restart failed"), "{notices:?}");
    offer_unsent(&shared, &ui);
    assert_eq!(told(&mut rx), (Vec::new(), Vec::new()), "once");
}

/// Voice was on, the engine restarted, and voice was off without a word (27 December).
#[test]
fn voice_goes_over_a_restart_once() {
    let dir = tempfile::tempdir().unwrap();
    let shared: SharedSession = Arc::new(Mutex::new(session_on_disk(dir.path())));
    let agent = Agent::new(spidair_agent::AgentConfig::new(
        Arc::new(Silent),
        spidair_types::Model::default(),
    ));
    let carried = |from: &str| carried_voice_of(&carried_entries(&lock(&shared)), from);
    write_carried(&shared, "aaaa", &host(), &agent, None).unwrap();
    assert_eq!(carried("aaaa"), VoiceBefore::Off);
    let muted = json!({"muted": true});
    write_carried(&shared, "aaaa", &host(), &agent, Some(muted)).unwrap();
    assert_eq!(carried("aaaa"), VoiceBefore::On { muted: true });
    assert_eq!(carried("bbbb"), VoiceBefore::Unknown, "another restart's");
    lock(&shared)
        .append_custom(ENTRY_TYPE, Some(json!({"from": "aaaa"})))
        .unwrap();
    assert_eq!(carried("aaaa"), VoiceBefore::Unknown, "a later start of the session");
}

/// A restart that worked has its marker behind the queues it carried: they were sent, and a later start leaves them alone.
#[test]
fn messages_the_new_engine_sent_are_not_offered_again() {
    let dir = tempfile::tempdir().unwrap();
    let shared: SharedSession = Arc::new(Mutex::new(session_on_disk(dir.path())));
    let agent = Agent::new(spidair_agent::AgentConfig::new(
        Arc::new(Silent),
        spidair_types::Model::default(),
    ));
    agent.steer(UserMessage::new("a steer"));
    write_carried(&shared, "aaaa", &host(), &agent, None).unwrap();
    lock(&shared)
        .append_custom(ENTRY_TYPE, Some(json!({"from": "aaaa"})))
        .unwrap();
    let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
    offer_unsent(&shared, &ui);
    assert_eq!(told(&mut rx), (Vec::new(), Vec::new()));
}

/// The new engine got the provider and the model id as two flags, and an id with a `/` was then read as another provider's
/// model: the session went on with another account.
#[test]
fn a_restart_stays_on_the_provider_of_a_model_id_with_a_slash() {
    let line = resume_args(
        &[],
        Path::new("/tmp/session.jsonl"),
        "router",
        "anthropic/claude-sonnet-4-5",
        ThinkingLevel::Off,
    );
    let line: Vec<&str> = line.iter().map(|value| value.to_str().unwrap()).collect();
    let pattern = crate::setup::model_pattern(&args(&line), None).unwrap();
    assert_eq!(pattern.as_deref(), Some("router/anthropic/claude-sonnet-4-5"));
}

#[test]
fn a_named_provider_keeps_a_model_id_with_a_slash() {
    for (model, wanted) in [
        ("claude", "router/claude"),
        ("anthropic/claude", "router/anthropic/claude"),
        ("router/claude", "router/claude"),
        ("router-2/claude", "router/router-2/claude"),
    ] {
        let parsed = args(&["--provider", "router", "--model", model]);
        let pattern = crate::setup::model_pattern(&parsed, None).unwrap();
        assert_eq!(pattern.as_deref(), Some(wanted));
    }
}

/// Plan mode came back on after a restart that followed an approved plan, and went off when the operator had turned it on.
#[test]
fn plan_mode_goes_over_a_restart_as_it_is() {
    let meta = Meta {
        from: "a".into(),
        to: "b".into(),
        from_version: "1".into(),
        to_version: "2".into(),
        preflight: Duration::ZERO,
        reason: None,
        who: Who::Operator,
    };
    for plan in [Some(true), Some(false), None] {
        let env = restart_env(&meta, None, plan, None);
        let read = |key: &str| {
            let (_, value) = env.iter().find(|(name, _)| name == key)?;
            value.as_ref().map(|value| value.to_str().unwrap().to_owned())
        };
        assert_eq!(plan_at_start(read), plan);
    }
    assert_eq!(plan_at_start(|_| Some("maybe".into())), None);
}

/// The new engine works in the folder of the old one, whatever the session records and wherever a launcher starts it.
#[test]
fn the_folder_goes_over_a_restart() {
    let meta = Meta {
        from: "a".into(),
        to: "b".into(),
        from_version: "1".into(),
        to_version: "2".into(),
        preflight: Duration::ZERO,
        reason: None,
        who: Who::Operator,
    };
    let given = |folder: Option<&Path>| {
        let env = restart_env(&meta, None, None, folder);
        folder_at_start(|key| {
            let (_, value) = env.iter().find(|(name, _)| name == key)?;
            value.as_ref().map(|value| value.to_str().unwrap().to_owned())
        })
    };
    assert_eq!(given(Some(Path::new("/work/here"))), Some(PathBuf::from("/work/here")));
    assert_eq!(given(None), None);
}

/// The plan mode the engine has when it hands over, not the one it had when it started.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_hand_over_carries_the_plan_mode_of_the_moment() {
    let dir = tempfile::tempdir().unwrap();
    let candidate = script(dir.path(), "next-spidair", "echo 'spidair 0.2.0 (0003)'; exit 0");
    let (handle, shared) = attached(dir.path());
    let plan = PlanMode::default();
    handle.follow_plan(plan.clone());
    let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let approver = Approver::new(dir.path(), spidair_approve::Mode::Write);
    handle.request(candidate.to_str(), None, false, Who::Agent).unwrap();
    plan.set(true);
    handle.follow_voice(|| Some(json!({"muted": false})));
    assert!(hand_over(&handle, &ui, Some(&shared), &approver, &host()));
    let UiRequest::Handover(handover) = next_within(&mut rx).await else {
        panic!("the hand-over request")
    };
    let read = |key: &str| {
        let (_, value) = handover.env.iter().find(|(name, _)| name == key)?;
        value.as_ref().map(|value| value.to_str().unwrap().to_owned())
    };
    assert_eq!(plan_at_start(read), Some(true));
    let from = read("SPIDAIR_RESTARTED").unwrap();
    let voice = carried_voice_of(&carried_entries(&lock(&shared)), &from);
    assert_eq!(voice, VoiceBefore::On { muted: false });
}
