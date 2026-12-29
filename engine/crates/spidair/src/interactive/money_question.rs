//! A question whose answer only saves money (the cache expired, this build re-writes the cached prompt, a level change
//! re-reads it) and what happens when nobody is there to answer it. The operator is asked while they are there, with the cost
//! (their rule, 2026-12-17). When no key was pressed for `cache-control.unattendedMinutes` (5), the question is not put, or is
//! taken down, and the cheap answer is taken: on 24 Dec 2026 such a question held a night's work from 04:21 to 10:14.
//! Approvals and the model's own questions do not come here: they wait for the operator.

use std::time::{Duration, Instant};

use spidair_provider::MIN_CONTEXT_TOKENS;
use spidair_tui::app::{AppCommand, Presence, UiRequest};
use tokio::sync::oneshot;

use super::waiting::{COMPACTING, Waiting};
use super::{Controls, cache_idle, predicted_bust};
use crate::approval_forward::Waits;
use crate::ext_host::log_line;

/// Whether the operator is there to be asked.
#[derive(Clone)]
pub(crate) struct Attendance {
    /// When they last pressed a key, as the app sees it.
    pub(super) presence: Presence,
    /// The dialogs that wait for them: herdr says `blocked` while one does.
    pub(super) waits: Waits,
    /// How long without a key until nobody is there.
    pub(super) patience: Duration,
}

impl Attendance {
    /// How much longer to wait for a key; zero when nobody is there.
    fn left(&self) -> Duration {
        self.patience.saturating_sub(self.presence.idle(Instant::now()))
    }

    /// Nobody pressed a key for the whole patience.
    pub(super) fn nobody(&self) -> bool {
        self.left().is_zero()
    }

    /// The patience in words: `5 min`, `30 s`.
    fn patience_text(&self) -> String {
        let seconds = self.patience.as_secs();
        if seconds >= 60 && seconds.is_multiple_of(60) {
            format!("{} min", seconds / 60)
        } else {
            format!("{seconds} s")
        }
    }
}

/// How a question ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Answer {
    /// The index of the chosen line.
    Choice(usize),
    /// Esc.
    Cancelled,
    /// Nobody was there to answer.
    Nobody,
}

/// Puts `question` with `choices` to the operator; `alone` says in the question what happens without an answer.
pub(super) async fn ask(controls: &Controls, question: &str, choices: &[&str], alone: &str) -> Answer {
    let attendance = &controls.attendance;
    if attendance.nobody() {
        return Answer::Nobody;
    }
    let (reply, mut answer) = oneshot::channel();
    let shown = UiRequest::Select {
        title: format!(
            "{question}\n\nWithout a key for {}, {alone}.",
            attendance.patience_text()
        ),
        items: choices.iter().map(|c| (*c).to_owned()).collect(),
        reply,
    };
    if controls.ui.send(shown).is_err() {
        return Answer::Cancelled;
    }
    let _waiting = attendance.waits.begin();
    loop {
        tokio::select! {
            biased;
            chosen = &mut answer => return chosen.ok().flatten().map_or(Answer::Cancelled, Answer::Choice),
            () = tokio::time::sleep(attendance.left()) => {
                if attendance.nobody() {
                    return Answer::Nobody;
                }
            }
        }
    }
}

/// Says in the transcript and in `spidair.log` what was done about `question` without the operator.
pub(super) fn say(controls: &Controls, question: &str, done: &str) {
    let text = format!(
        "No key pressed for {}, so {done}. The question was: {}",
        controls.attendance.patience_text(),
        question.replace('\n', ". ")
    );
    log_line(&text);
    controls.ui.send(UiRequest::Notice { text }).ok();
}

/// The cheap answer to `question` about re-sending `tokens`, when nobody is there: compact first. A context too small to be
/// worth it goes as it is. `false` when the compaction failed: a large context is never sent as it is without the operator.
pub(super) async fn compact_alone(controls: &Controls, question: &str, tokens: u64) -> bool {
    if tokens < MIN_CONTEXT_TOKENS {
        say(
            controls,
            question,
            "the work went on without compacting (the context is small)",
        );
        return true;
    }
    let line = Waiting::start(controls.ui.clone(), COMPACTING);
    let compacted = controls.compact().await;
    drop(line);
    let done = if compacted {
        "the conversation was compacted first, then the work went on"
    } else {
        "it should be compacted first, but that failed: nothing was sent, and the next message tries again"
    };
    say(controls, question, done);
    compacted
}

/// Asks what `command` needs asked before the agent gets it; `false` when it is not to be sent now.
pub(super) async fn may_send(controls: &Controls, command: &AppCommand) -> bool {
    match command {
        // A prompt after a long idle period, or the first one of a resumed session.
        AppCommand::Prompt(_) => cache_idle::before_prompt(controls, None).await,
        AppCommand::FromProgram(text) => cache_idle::before_prompt(controls, Some(text)).await,
        // What the engine goes on with by itself after a restart.
        AppCommand::Continuation(_) | AppCommand::StartQueued => predicted_bust::before_own_run(controls).await,
        _ => true,
    }
}

/// Keeps what `command` was to send, which [`may_send`] refused: the operator's prompt goes back into the editor, any other
/// message goes with the next one. Queued messages stay queued: the next prompt's run takes them.
pub(super) fn keep_unsent(controls: &Controls, command: AppCommand) {
    match command {
        AppCommand::Prompt(text) => {
            controls.ui.send(UiRequest::ReturnPrompt(text)).ok();
        }
        AppCommand::Continuation(text) | AppCommand::FromProgram(text) => {
            controls.agent.notice(controls.prompt_message(&text, true));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use spidair_agent::{Agent, AgentConfig};
    use spidair_loop::AWAY_STATUS;
    use spidair_types::{AssistantMessage, Message, Model, ModelCost, Usage, UserMessage};
    use tokio::sync::Semaphore;
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

    use super::super::tests::{Gated, controls, next_request};
    use super::super::{Controls, apply_commands};
    use super::*;

    /// A resumed session of another build whose first request re-writes `cached` tokens, with a loop that takes commands and
    /// the requests the model gets. `patience` is how long the operator, who was just there, may press no key.
    struct Rig {
        controls: Controls,
        ui: UnboundedReceiver<UiRequest>,
        requests: UnboundedReceiver<Vec<Message>>,
        commands: UnboundedSender<AppCommand>,
    }

    fn rig(cached: u64, patience: Duration, away: bool) -> Rig {
        let model = Model {
            provider: "anthropic".into(),
            id: "claude-haiku-5-5".into(),
            api: "anthropic-messages".into(),
            compat: Some(serde_json::json!({"supportsMidConvoEffort": true})),
            ..Model::default()
        };
        let answer = AssistantMessage {
            provider: model.provider.clone(),
            model: model.id.clone(),
            timestamp: 10,
            usage: Usage {
                cache_read: cached,
                ..Usage::default()
            },
            request_settings: Some("mid-convo-effort-1/0000000000000000".into()),
            ..AssistantMessage::default()
        };
        rig_of(model, answer, patience, away)
    }

    /// A session of this build whose cache expired: its last answer, of `tokens`, is two hours old.
    fn idle_rig(tokens: u64, patience: Duration) -> Rig {
        let model = Model {
            provider: "anthropic".into(),
            id: "claude-sonnet-4-5".into(),
            cost: ModelCost {
                input: 3.0,
                ..ModelCost::default()
            },
            ..Model::default()
        };
        let answer = AssistantMessage {
            timestamp: spidair_types::ids::now_ms() - 2 * 60 * 60 * 1000,
            usage: Usage {
                total_tokens: tokens,
                ..Usage::default()
            },
            ..AssistantMessage::default()
        };
        rig_of(model, answer, patience, false)
    }

    fn rig_of(model: Model, answer: AssistantMessage, patience: Duration, away: bool) -> Rig {
        let (started, requests) = unbounded_channel();
        let gate = Arc::new(Semaphore::new(10));
        let agent = Agent::new(AgentConfig::new(Arc::new(Gated { gate, started }), model));
        agent.replace_messages(vec![UserMessage::new("hi").into(), Message::Assistant(answer)]);
        let (mut controls, ui) = controls(agent, Vec::new());
        controls.attendance.patience = patience;
        if away {
            let mut statuses = controls.ext.statuses.lock().unwrap();
            statuses.insert(AWAY_STATUS.to_owned(), Some("afk since 04:21 UTC".to_owned()));
        }
        let (commands, rx) = unbounded_channel();
        tokio::spawn(apply_commands(controls.clone(), rx));
        Rig {
            controls,
            ui,
            requests,
            commands,
        }
    }

    const SOON: Duration = Duration::from_secs(5);
    const LONG: Duration = Duration::from_mins(5);

    impl Rig {
        fn send(&self, command: AppCommand) {
            self.commands.send(command).unwrap();
        }

        /// The next question: its title, its choices and where the answer goes.
        async fn question(&mut self) -> (String, Vec<String>, oneshot::Sender<Option<usize>>) {
            shown(&mut self.ui, |request| match request {
                UiRequest::Select { title, items, reply } => Some((title, items, reply)),
                _ => None,
            })
            .await
        }

        /// The next line of the transcript about a question; a question on the way to it fails the test.
        async fn said(&mut self) -> String {
            shown(&mut self.ui, |request| match request {
                UiRequest::Notice { text } => Some(text),
                UiRequest::Select { title, .. } => panic!("asked: {title}"),
                _ => None,
            })
            .await
        }
    }

    /// The first request to the screen that `wanted` takes something from.
    async fn shown<T>(ui: &mut UnboundedReceiver<UiRequest>, mut wanted: impl FnMut(UiRequest) -> Option<T>) -> T {
        loop {
            let request = tokio::time::timeout(SOON, ui.recv()).await.expect("a request in time");
            if let Some(found) = wanted(request.expect("the loop runs")) {
                return found;
            }
        }
    }

    #[tokio::test]
    async fn a_question_nobody_answers_is_taken_down_and_says_so() {
        let mut rig = rig(50_000, Duration::from_millis(400), false);
        rig.send(AppCommand::Continuation("the engine restarted".into()));
        let (title, _, reply) = rig.question().await;
        assert!(
            title.ends_with("\n\nWithout a key for 0 s, it compacts first by itself."),
            "{title}"
        );
        assert!(rig.controls.attendance.waits.any(), "herdr says blocked meanwhile");
        let said = rig.said().await;
        assert!(reply.is_closed(), "the dialog is taken down");
        assert!(!rig.controls.attendance.waits.any());
        // The test's agent has no compaction: a large context is not sent without one.
        assert!(
            said.contains("about 50,000 tokens") && said.contains("that failed: nothing was sent"),
            "{said}"
        );
        assert!(rig.requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_key_keeps_the_question_open_for_the_whole_patience_again() {
        let mut rig = rig(50_000, Duration::from_millis(600), false);
        rig.send(AppCommand::Continuation("the engine restarted".into()));
        let (_, _, reply) = rig.question().await;
        for _ in 0..4 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            rig.controls.attendance.presence.touch(Instant::now());
            assert!(!reply.is_closed(), "the operator is there");
        }
        reply.send(Some(0)).unwrap();
        assert!(
            next_request(&mut rig.requests)
                .await
                .contains(&"the engine restarted".to_owned())
        );
    }

    #[tokio::test]
    async fn with_nobody_there_nothing_is_asked_and_a_small_context_goes_as_it_is() {
        let mut small = rig(39_999, Duration::ZERO, false);
        small.send(AppCommand::FromProgram("[wake] check".into()));
        let said = small.said().await;
        assert!(said.contains("the work went on without compacting"), "{said}");
        let texts = next_request(&mut small.requests).await;
        assert!(texts.iter().any(|t| t == "[wake] check"), "{texts:?}");
        let mut large = rig(40_000, Duration::ZERO, false);
        large.send(AppCommand::FromProgram("[wake] check".into()));
        let said = large.said().await;
        assert!(said.contains("should be compacted first"), "{said}");
        assert!(large.requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_level_change_nobody_confirms_is_not_made() {
        let mut rig = rig(50_000, Duration::ZERO, false);
        let (effort, level) = (spidair_types::ThinkingLevel::Medium, spidair_types::ThinkingLevel::High);
        assert_eq!(predicted_bust::ask_level(&rig.controls, effort, level).await, None);
        let said = rig.said().await;
        assert!(
            said.contains("so the level stays as it is. The question was: Changing the thinking level to high"),
            "{said}"
        );
    }

    /// The operator who cancelled knows: their next prompt goes. One that nobody answered was not cancelled by anybody.
    #[tokio::test]
    async fn a_cancelled_cache_question_is_not_asked_again_and_an_unanswered_one_is() {
        let mut rig = idle_rig(50_000, LONG);
        rig.send(AppCommand::Prompt("one".into()));
        let (title, _, reply) = rig.question().await;
        assert!(
            title.starts_with("The next message ") && title.contains("the last message was 2.0 h ago"),
            "{title}"
        );
        reply.send(None).unwrap();
        rig.send(AppCommand::Prompt("two".into()));
        let texts = next_request(&mut rig.requests).await;
        assert!(texts.iter().any(|t| t == "two"), "{texts:?}");

        let mut rig = idle_rig(50_000, Duration::from_millis(200));
        rig.send(AppCommand::Prompt("one".into()));
        // Held open: a dropped reply is an Esc.
        let _open = rig.question().await;
        assert!(rig.said().await.contains("nothing was sent"));
        rig.send(AppCommand::Prompt("two".into()));
        rig.question().await;
    }

    /// The resumed-session question was asked in away mode too, and then nobody could answer it.
    #[tokio::test]
    async fn away_mode_asks_nothing_about_a_resumed_session() {
        let mut rig = rig(50_000, LONG, true);
        rig.send(AppCommand::FromProgram("[wake] check".into()));
        assert!(
            next_request(&mut rig.requests)
                .await
                .contains(&"[wake] check".to_owned())
        );
        while let Ok(request) = rig.ui.try_recv() {
            let asked = matches!(request, UiRequest::Select { .. });
            assert!(!asked, "asked in away mode");
        }
    }

    #[tokio::test]
    async fn a_programs_message_put_off_goes_with_the_next_one() {
        let mut rig = rig(50_000, LONG, false);
        rig.send(AppCommand::FromProgram("[wake] check".into()));
        let (_, choices, reply) = rig.question().await;
        assert_eq!(choices[2], "Not now\tit goes with your next message");
        reply.send(Some(2)).unwrap();
        rig.send(AppCommand::Prompt("go on".into()));
        let (_, choices, reply) = rig.question().await;
        assert_eq!(choices[2], "Not now\tyour text stays in the prompt");
        reply.send(Some(0)).unwrap();
        let texts = next_request(&mut rig.requests).await;
        for text in ["[wake] check", "go on"] {
            assert!(texts.iter().any(|t| t == text), "{text}: {texts:?}");
        }
    }

    #[tokio::test]
    async fn a_cancelled_prompt_goes_back_to_the_editor() {
        let mut rig = rig(50_000, LONG, false);
        rig.send(AppCommand::Prompt("go on".into()));
        rig.question().await.2.send(None).unwrap();
        let kept = shown(&mut rig.ui, |request| match request {
            UiRequest::ReturnPrompt(text) => Some(text),
            _ => None,
        })
        .await;
        assert_eq!(kept, "go on");
        assert!(rig.requests.try_recv().is_err());
    }

    #[test]
    fn the_patience_is_said_in_minutes_when_it_is_whole_ones() {
        let said = |seconds| {
            Attendance {
                presence: Presence::default(),
                waits: Waits::default(),
                patience: Duration::from_secs(seconds),
            }
            .patience_text()
        };
        assert_eq!([said(300), said(60)], ["5 min", "1 min"]);
        assert_eq!([said(59), said(90)], ["59 s", "90 s"]);
    }
}
