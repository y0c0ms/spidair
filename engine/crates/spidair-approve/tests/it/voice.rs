//! The voice answer to an approval question, end to end over a simulated voice line (design 10.1 to 10.3; VM-72,
//! VM-74, VM-77, VM-78, VM-79).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use spidair_approve::voice::{LogSink, VoiceBridge, VoiceLine, VoiceLog, VoiceOutcome};
use spidair_approve::{Answer, AskBridge, AskRequest};
use spidair_types::BoxFuture;
use spidair_voice::question::Heard;

/// The guard of a test mutex (a poisoned one is still read: the test that poisoned it has already failed).
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A voice line on a simulated clock: each spoken text takes one second; an utterance is heard at its `opened_ms`.
#[derive(Default)]
struct Line {
    waits: std::sync::atomic::AtomicUsize,
    clock: Mutex<u64>,
    said: Mutex<Vec<String>>,
    heard: Mutex<VecDeque<Heard>>,
}

impl Line {
    fn with(utterances: &[(&str, u64)]) -> Arc<Self> {
        let line = Self::default();
        let mut queue = lock(&line.heard);
        for (text, opened_ms) in utterances {
            queue.push_back(Heard {
                text: (*text).to_owned(),
                opened_ms: *opened_ms,
                low_confidence: false,
            });
        }
        drop(queue);
        Arc::new(line)
    }

    /// The waits the channel was asked for (`wait_until` and `next_utterance`: the only timers a question has).
    fn waits(&self) -> usize {
        self.waits.load(Ordering::SeqCst)
    }

    fn said(&self) -> Vec<String> {
        lock(&self.said).clone()
    }
}

impl VoiceLine for Line {
    fn now_ms(&self) -> u64 {
        *lock(&self.clock)
    }

    fn say(&self, text: &str) -> BoxFuture<'_, ()> {
        let text = text.to_owned();
        Box::pin(async move {
            lock(&self.said).push(text);
            *lock(&self.clock) += 1_000;
        })
    }

    fn wait_until(&self, at_ms: u64) -> BoxFuture<'_, ()> {
        self.waits.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let mut clock = lock(&self.clock);
            *clock = (*clock).max(at_ms);
        })
    }

    fn next_utterance(&self, until_ms: u64) -> BoxFuture<'_, Option<Heard>> {
        self.waits.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let mut heard = lock(&self.heard);
            match heard.front() {
                Some(next) if next.opened_ms <= until_ms => {
                    let next = heard.pop_front();
                    let mut clock = lock(&self.clock);
                    *clock = (*clock).max(next.as_ref().map_or(0, |h| h.opened_ms));
                    next
                }
                _ => {
                    *lock(&self.clock) = until_ms;
                    None
                }
            }
        })
    }
}

fn logs() -> (Arc<Mutex<Vec<VoiceLog>>>, LogSink) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = {
        let lines = Arc::clone(&lines);
        Arc::new(move |log: VoiceLog| lock(&lines).push(log)) as LogSink
    };
    (lines, sink)
}

fn request(tool: &str, pattern: &str, summary: &str, offers_session: bool) -> AskRequest {
    AskRequest {
        tool: tool.to_owned(),
        pattern: pattern.to_owned(),
        summary: summary.to_owned(),
        detail: String::new(),
        offers_session,
        deny_focused: false,
    }
}

/// A destructive guard question for `rm -rf build-cache`, as the guard puts it.
fn rm_question() -> AskRequest {
    request(
        "bash",
        "rm.recursive-force-cwd-self bash rm -rf build-cache",
        "bash `rm -rf build-cache` (rm.recursive-force-cwd-self)",
        true,
    )
}

/// A guard question for a rule this build does not know (`mv.overwrite`): the guard's own shape.
fn unknown_rule_question() -> AskRequest {
    request(
        "bash",
        "mv.overwrite bash mv a.txt b.txt",
        "bash `mv a.txt b.txt` (mv.overwrite)",
        true,
    )
}

#[tokio::test]
async fn unknown_guard_rule_accepts_only_its_class_phrase() {
    let line = Line::with(&[("yes", 1_500), ("confirm command", 4_600)]);
    let (lines, sink) = logs();
    let bridge = VoiceBridge::new(
        Arc::clone(&line) as Arc<dyn VoiceLine>,
        Arc::new(AtomicBool::new(false)),
        sink,
    );
    assert_eq!(bridge.ask(unknown_rule_question()).await, Answer::AllowOnce);
    let said = line.said();
    assert!(said[0].contains("Say confirm command"), "{said:?}");
    let outcomes: Vec<VoiceOutcome> = lock(&lines).iter().map(|l| l.outcome).collect();
    assert_eq!(outcomes, [VoiceOutcome::ReAsk, VoiceOutcome::Allow]);
}

#[tokio::test]
async fn unknown_guard_rule_never_allows_yes_or_allow() {
    let line = Line::with(&[("yes", 1_500), ("allow", 4_600)]);
    let (lines, sink) = logs();
    let bridge = VoiceBridge::new(
        Arc::clone(&line) as Arc<dyn VoiceLine>,
        Arc::new(AtomicBool::new(false)),
        sink,
    );
    assert_eq!(bridge.ask(unknown_rule_question()).await, Answer::Deny);
    let outcomes: Vec<VoiceOutcome> = lock(&lines).iter().map(|l| l.outcome).collect();
    assert!(!outcomes.contains(&VoiceOutcome::Allow), "{outcomes:?}");
}

#[tokio::test]
async fn approval_with_dotted_program_keeps_yes() {
    // an approval whose key is a dotted program path is still an approval: yes allows it once
    let line = Line::with(&[("yes", 3_500)]);
    let (_lines, sink) = logs();
    let bridge = VoiceBridge::new(
        Arc::clone(&line) as Arc<dyn VoiceLine>,
        Arc::new(AtomicBool::new(false)),
        sink,
    );
    let build = request("bash", "./build.sh", "bash `./build.sh`", false);
    assert_eq!(bridge.ask(build).await, Answer::AllowOnce);
}

/// A voice line whose listening hangs while `hang` is set: a question dropped while it waits never ends by itself.
#[derive(Default)]
struct Hanging {
    hang: AtomicBool,
    clock: Mutex<u64>,
    waits: std::sync::atomic::AtomicUsize,
}

impl VoiceLine for Hanging {
    fn now_ms(&self) -> u64 {
        *lock(&self.clock)
    }

    fn say(&self, _text: &str) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            *lock(&self.clock) += 1_000;
        })
    }

    fn wait_until(&self, _at_ms: u64) -> BoxFuture<'_, ()> {
        let waits = self.waits.fetch_add(1, Ordering::SeqCst);
        assert!(waits < 1_000, "a question waits for the line forever");
        Box::pin(async {
            tokio::task::yield_now().await;
        })
    }

    fn next_utterance(&self, _until_ms: u64) -> BoxFuture<'_, Option<Heard>> {
        if self.hang.load(Ordering::SeqCst) {
            return Box::pin(std::future::pending());
        }
        // after the echo window of the question's own speech: the answer is judged
        let opened_ms = *lock(&self.clock) + 3_000;
        *lock(&self.clock) = opened_ms;
        Box::pin(async move {
            Some(Heard {
                text: "yes".to_owned(),
                opened_ms,
                low_confidence: false,
            })
        })
    }
}

#[tokio::test]
async fn dropped_question_gives_back_the_line() {
    // a question dropped while it waits for an answer must not hold the turn: the next question is asked and answered
    let line = Arc::new(Hanging::default());
    let (_lines, sink) = logs();
    let bridge = VoiceBridge::new(
        Arc::clone(&line) as Arc<dyn VoiceLine>,
        Arc::new(AtomicBool::new(false)),
        sink,
    );
    line.hang.store(true, Ordering::SeqCst);
    let mut dropped = bridge.ask(request("edit", "src", "edit `src/a.rs`", false));
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    assert!(
        dropped.as_mut().poll(&mut cx).is_pending(),
        "the first question is waiting"
    );
    drop(dropped);
    line.hang.store(false, Ordering::SeqCst);
    let next = bridge.ask(request("edit", "src", "edit `src/b.rs`", false)).await;
    assert_eq!(next, Answer::AllowOnce);
}

#[tokio::test]
async fn vm77_away_takes_no_voice_answer() {
    let line = Line::with(&[("confirm delete", 500)]);
    let (lines, sink) = logs();
    let away = Arc::new(AtomicBool::new(true));
    let bridge = VoiceBridge::new(Arc::clone(&line) as Arc<dyn VoiceLine>, Arc::clone(&away), sink);
    let answer = bridge.ask(rm_question()).await;
    assert_eq!(answer, Answer::Deny);
    assert!(line.said().is_empty(), "nothing is read aloud while away");
    assert!(lock(&lines).is_empty());
    away.store(false, Ordering::SeqCst);
}

#[tokio::test]
async fn vm74_destructive_question_allows_only_the_class_phrase() {
    let line = Line::with(&[("yes", 1_500), ("confirm delete", 4_600)]);
    let (lines, sink) = logs();
    let bridge = VoiceBridge::new(
        Arc::clone(&line) as Arc<dyn VoiceLine>,
        Arc::new(AtomicBool::new(false)),
        sink,
    );
    let answer = bridge.ask(rm_question()).await;
    assert_eq!(answer, Answer::AllowOnce, "only the class phrase allows");
    let said = line.said();
    assert_eq!(
        said.len(),
        2,
        "the question, then the re-ask of the refused answer: {said:?}"
    );
    assert!(said[0].contains("Say confirm delete"), "{said:?}");
    assert!(said[0].contains("build-cache"), "{said:?}");
    let outcomes: Vec<VoiceOutcome> = lock(&lines).iter().map(|l| l.outcome).collect();
    assert_eq!(outcomes, [VoiceOutcome::ReAsk, VoiceOutcome::Allow]);
}

#[tokio::test]
async fn vm78_two_reasks_deny_and_say_what() {
    let line = Line::with(&[("confirm delay", 1_500), ("confirm deleted", 3_500)]);
    let (_lines, sink) = logs();
    let bridge = VoiceBridge::new(
        Arc::clone(&line) as Arc<dyn VoiceLine>,
        Arc::new(AtomicBool::new(false)),
        sink,
    );
    assert_eq!(bridge.ask(rm_question()).await, Answer::Deny);
    let said = line.said();
    assert!(said.last().expect("a line").starts_with("Denied: "), "{said:?}");
}

#[tokio::test]
async fn vm72_no_answer_times_out_and_logs_once() {
    let line = Line::with(&[]);
    let (lines, sink) = logs();
    let bridge = VoiceBridge::new(
        Arc::clone(&line) as Arc<dyn VoiceLine>,
        Arc::new(AtomicBool::new(false)),
        sink,
    );
    let answer = bridge.ask(request("edit", "edit", "edit `src/a.rs`", false)).await;
    assert_eq!(answer, Answer::TimedOut(std::time::Duration::from_secs(30)));
    let outcomes: Vec<VoiceOutcome> = lock(&lines).iter().map(|l| l.outcome).collect();
    assert_eq!(outcomes, [VoiceOutcome::Timeout]);
}

#[tokio::test]
async fn vm79_each_answer_logged_once_with_its_rule() {
    let line = Line::with(&[("confirm delete", 3_500)]);
    let (lines, sink) = logs();
    let bridge = VoiceBridge::new(
        Arc::clone(&line) as Arc<dyn VoiceLine>,
        Arc::new(AtomicBool::new(false)),
        sink,
    );
    assert_eq!(bridge.ask(rm_question()).await, Answer::AllowOnce);
    let logs = lock(&lines);
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].rule, "rm.recursive-force-cwd-self");
    assert_eq!(logs[0].outcome, VoiceOutcome::Allow);
}

#[tokio::test]
async fn approval_yes_and_session_offer() {
    let line = Line::with(&[("allow for this session", 3_500)]);
    let (_lines, sink) = logs();
    let bridge = VoiceBridge::new(
        Arc::clone(&line) as Arc<dyn VoiceLine>,
        Arc::new(AtomicBool::new(false)),
        sink,
    );
    let answer = bridge.ask(request("edit", "src", "edit `src/a.rs`", true)).await;
    assert_eq!(answer, Answer::AllowSession);
    assert!(line.said()[0].contains("allow for this session"), "{:?}", line.said());
}

#[tokio::test]
async fn vm80_secret_third_try_allow_once_and_no_session() {
    let line = Line::with(&[("allow for this session", 1_500), ("allow once", 4_600)]);
    let (_lines, sink) = logs();
    let bridge = VoiceBridge::new(
        Arc::clone(&line) as Arc<dyn VoiceLine>,
        Arc::new(AtomicBool::new(false)),
        sink,
    );
    let secret = request(
        "bash",
        "secret.file bash cat .env",
        "bash `cat .env` (secret.file)",
        false,
    );
    assert_eq!(bridge.ask(secret).await, Answer::AllowOnce);
    assert!(line.said()[0].contains("allow once"), "{:?}", line.said());
}

#[tokio::test]
async fn f20_question_echo_is_not_an_answer() {
    // the question's own speech ends at 1 000 ms and listening opens at 1 300: its echo of the class phrase at 1 500
    // is ignored, so the "no" said after the echo window decides
    let line = Line::with(&[("confirm delete", 1_500), ("no", 3_500)]);
    let (lines, sink) = logs();
    let bridge = VoiceBridge::new(
        Arc::clone(&line) as Arc<dyn VoiceLine>,
        Arc::new(AtomicBool::new(false)),
        sink,
    );
    assert_eq!(bridge.ask(rm_question()).await, Answer::Deny);
    let outcomes: Vec<VoiceOutcome> = lock(&lines).iter().map(|l| l.outcome).collect();
    assert_eq!(
        outcomes,
        [VoiceOutcome::Deny],
        "the echo is neither an answer nor a re-ask"
    );
}

#[tokio::test]
async fn idle_bridge_holds_no_timer_without_a_pending_question() {
    // VM-190 to VM-196 (design 4.5): with no question pending the bridge waits on nothing; the timeout exists only as the
    // channel's wait inside a question
    let line = Line::with(&[("yes", 3_500)]);
    let (_lines, sink) = logs();
    let bridge = VoiceBridge::new(
        Arc::clone(&line) as Arc<dyn VoiceLine>,
        Arc::new(AtomicBool::new(false)),
        sink,
    );
    assert_eq!(line.waits(), 0, "constructing the bridge arms no timer");
    let answer = bridge.ask(request("edit", "src", "edit `src/a.rs`", false)).await;
    assert_eq!(answer, Answer::AllowOnce);
    let during = line.waits();
    assert!(during > 0, "the question itself waits on the channel");
    // decided: nothing waits any more. A timer or poll left behind would hold the line, so only this test does
    drop(bridge);
    assert_eq!(
        Arc::strong_count(&line),
        1,
        "a decided question leaves no timer or poll behind"
    );
    assert_eq!(line.waits(), during);
}

/// A voice line whose first question gets no answer: it records what is said and until when a waiting question sleeps.
struct Busy {
    said: Mutex<Vec<String>>,
    waits: Mutex<Vec<u64>>,
    /// The utterances still to hear; with none left the line only listens.
    heard: Mutex<VecDeque<Heard>>,
}

impl VoiceLine for Busy {
    fn now_ms(&self) -> u64 {
        5_000
    }

    fn say(&self, text: &str) -> BoxFuture<'_, ()> {
        lock(&self.said).push(text.to_owned());
        Box::pin(async {})
    }

    fn wait_until(&self, at_ms: u64) -> BoxFuture<'_, ()> {
        lock(&self.waits).push(at_ms);
        Box::pin(tokio::task::yield_now())
    }

    fn next_utterance(&self, _until_ms: u64) -> BoxFuture<'_, Option<Heard>> {
        match lock(&self.heard).pop_front() {
            Some(heard) => Box::pin(async { Some(heard) }),
            None => Box::pin(std::future::pending()),
        }
    }
}

/// Two calls ask at once: the second is not read into the first, where a "yes" would answer the wrong one. It looks for its
/// turn ten times a second, not in a busy loop.
#[tokio::test]
async fn a_second_question_is_silent_until_the_first_is_over() {
    let line = Arc::new(Busy {
        said: Mutex::default(),
        waits: Mutex::default(),
        heard: Mutex::default(),
    });
    let (_lines, sink) = logs();
    let bridge = VoiceBridge::new(
        Arc::clone(&line) as Arc<dyn VoiceLine>,
        Arc::new(AtomicBool::new(false)),
        sink,
    );
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let mut first = bridge.ask(request("edit", "src", "edit `src/a.rs`", false));
    assert!(first.as_mut().poll(&mut cx).is_pending());
    assert_eq!(*lock(&line.waits), [] as [u64; 0], "a free line is taken at once");
    let mut second = bridge.ask(request("edit", "src", "edit `src/b.rs`", false));
    assert!(second.as_mut().poll(&mut cx).is_pending());
    let said = lock(&line.said).clone();
    assert!(said.len() == 1 && said[0].contains("src/a.rs"), "{said:?}");
    assert_eq!(*lock(&line.waits), [5_100]);

    drop(first);
    lock(&line.heard).push_back(Heard {
        text: "yes".to_owned(),
        opened_ms: 9_000,
        low_confidence: false,
    });
    assert_eq!(second.await, Answer::AllowOnce);
    assert!(lock(&line.said)[1].contains("src/b.rs"));
}

/// A question that ends with a rule in brackets is the guard's, whatever its key: a "yes" must not allow it.
#[tokio::test]
async fn a_rule_at_the_end_of_the_summary_makes_it_a_guard_question() {
    let line = Line::with(&[("yes", 1_500), ("confirm delete", 4_600)]);
    let (lines, sink) = logs();
    let bridge = VoiceBridge::new(
        Arc::clone(&line) as Arc<dyn VoiceLine>,
        Arc::new(AtomicBool::new(false)),
        sink,
    );
    let req = request("bash", "rm", "bash `rm -rf x` (rm.recursive-force-cwd-self)", false);
    assert_eq!(bridge.ask(req).await, Answer::AllowOnce);
    let logged: Vec<(String, VoiceOutcome)> = lock(&lines).iter().map(|l| (l.rule.clone(), l.outcome)).collect();
    let rule = "rm.recursive-force-cwd-self".to_owned();
    assert_eq!(
        logged,
        [(rule.clone(), VoiceOutcome::ReAsk), (rule, VoiceOutcome::Allow)]
    );
}

/// Other words in brackets are not a rule: the question stays an approval, which a "yes" answers.
#[tokio::test]
async fn brackets_that_hold_no_rule_leave_an_approval_question() {
    for summary in [
        "a subagent on model a/tiny (unmarked)",
        "a subagent on model a/tiny (version 1.2 preview)",
    ] {
        let line = Line::with(&[("yes", 3_500)]);
        let (lines, sink) = logs();
        let bridge = VoiceBridge::new(
            Arc::clone(&line) as Arc<dyn VoiceLine>,
            Arc::new(AtomicBool::new(false)),
            sink,
        );
        let req = request("subagent", "model a/tiny", summary, false);
        assert_eq!(bridge.ask(req).await, Answer::AllowOnce, "{summary}");
        assert_eq!(lock(&lines)[0].rule, "approve", "{summary}");
    }
}
