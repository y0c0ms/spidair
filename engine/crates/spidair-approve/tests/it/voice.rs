//! The voice answer to an approval question, end to end over a simulated voice line (design 10.1 to 10.3; VM-72, VM-74,
//! VM-77, VM-78, VM-79). A destructive question takes two accepts; the other questions take one answer.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use spidair_approve::voice::{
    HeardAs, LogSink, VoiceBridge, VoiceLine, VoiceLog, VoiceOutcome, VoicePhase, VoiceStatus, shell_rule,
};
use spidair_approve::{Answer, AskBridge, AskRequest};
use spidair_types::BoxFuture;
use spidair_voice::question::Heard;

/// The guard of a test mutex (a poisoned one is still read: the test that poisoned it has already failed).
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The time the bridge reports for a timeout: the screen dialog's own wait (VM-72).
const SIXTY_SECONDS: std::time::Duration = std::time::Duration::from_secs(60);

/// A voice line on a simulated clock: each spoken text takes one second; an utterance is heard at its `opened_ms`.
/// `events` keeps the order of the calls the bridge makes (open, say, close, tell), and `playing` stays set once a line is
/// told: its speech goes on after the answer is returned.
#[derive(Default)]
struct Line {
    waits: AtomicUsize,
    clock: Mutex<u64>,
    said: Mutex<Vec<String>>,
    heard: Mutex<VecDeque<Heard>>,
    events: Mutex<Vec<String>>,
    playing: AtomicBool,
    /// What each spoken line returns, in order; a line past the list is played to its end.
    says: Mutex<VecDeque<bool>>,
    /// What the bridge told the screen of the question, in order.
    statuses: Mutex<Vec<VoiceStatus>>,
}

impl Line {
    fn with(utterances: &[(&str, u64)]) -> Arc<Self> {
        Self::scripted(utterances, &[])
    }

    /// A line whose first spoken texts return `says` (false: not played to its end).
    fn scripted(utterances: &[(&str, u64)], says: &[bool]) -> Arc<Self> {
        let line = Self::default();
        lock(&line.says).extend(says.iter().copied());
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

    fn events(&self) -> Vec<String> {
        lock(&self.events).clone()
    }

    fn playing(&self) -> bool {
        self.playing.load(Ordering::SeqCst)
    }

    /// The utterances the bridge has not taken yet.
    fn heard_left(&self) -> usize {
        lock(&self.heard).len()
    }
}

impl VoiceLine for Line {
    fn now_ms(&self) -> u64 {
        *lock(&self.clock)
    }

    fn open(&self) {
        lock(&self.events).push("open".to_owned());
    }

    fn close(&self) {
        lock(&self.events).push("close".to_owned());
    }

    fn say(&self, text: &str) -> BoxFuture<'_, bool> {
        let text = text.to_owned();
        let played = lock(&self.says).pop_front().unwrap_or(true);
        Box::pin(async move {
            lock(&self.events).push(format!("say:{text}"));
            lock(&self.said).push(text);
            *lock(&self.clock) += 1_000;
            played
        })
    }

    fn tell(&self, text: &str) {
        lock(&self.events).push(format!("tell:{text}"));
        lock(&self.said).push(text.to_owned());
        self.playing.store(true, Ordering::SeqCst);
    }

    fn status(&self, status: &VoiceStatus) {
        lock(&self.statuses).push(status.clone());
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

fn outcomes_of(lines: &Arc<Mutex<Vec<VoiceLog>>>) -> Vec<VoiceOutcome> {
    lock(lines).iter().map(|l| l.outcome).collect()
}

fn request(tool: &str, pattern: &str, summary: &str, offers_session: bool) -> AskRequest {
    AskRequest {
        tool: tool.to_owned(),
        pattern: pattern.to_owned(),
        summary: summary.to_owned(),
        detail: String::new(),
        offers_session,
        deny_focused: false,
        rule: None,
    }
}

/// A guard question for `rule` and `command`, as the guard puts it: the key is `rule tool command`, the rule is set.
fn guard_request(rule: &str, command: &str, offers_session: bool) -> AskRequest {
    AskRequest {
        rule: Some(rule.to_owned()),
        ..request(
            "bash",
            &format!("{rule} bash {command}"),
            &format!("bash `{command}` ({rule})"),
            offers_session,
        )
    }
}

/// A destructive guard question for `rm -rf build-cache`, as the guard puts it.
fn rm_question() -> AskRequest {
    guard_request("rm.recursive-force-cwd-self", "rm -rf build-cache", true)
}

/// A guard question for a rule this build does not know (`mv.overwrite`): the guard's own shape.
fn unknown_rule_question() -> AskRequest {
    guard_request("mv.overwrite", "mv a.txt b.txt", true)
}

/// The bridge over `line`, with the logs it writes.
fn bridge_over(line: &Arc<dyn VoiceLine>, away: bool) -> (VoiceBridge, Arc<Mutex<Vec<VoiceLog>>>) {
    let (lines, sink) = logs();
    let bridge = VoiceBridge::new(Arc::clone(line), Arc::new(AtomicBool::new(away)), sink);
    (bridge, lines)
}

#[tokio::test]
async fn unknown_guard_rule_takes_two_accepts_and_says_so() {
    let line = Line::with(&[("yes", 1_500), ("accept", 4_600), ("accept", 8_000)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(bridge.ask(unknown_rule_question()).await, Answer::AllowOnce);
    let said = line.said();
    assert!(said[0].ends_with("Shall I run it?"), "{said:?}");
    assert!(
        said[1].contains("Say accept, or reject."),
        "a yes is a re-ask: {said:?}"
    );
    assert!(said[2].starts_with("This will happen: "), "{said:?}");
    assert_eq!(
        outcomes_of(&lines),
        [VoiceOutcome::ReAsk, VoiceOutcome::Confirm, VoiceOutcome::Allow]
    );
}

#[tokio::test]
async fn unknown_guard_rule_never_allows_yes_or_allow() {
    let line = Line::with(&[("yes", 1_500), ("allow", 4_600)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(bridge.ask(unknown_rule_question()).await, Answer::Deny);
    let outcomes = outcomes_of(&lines);
    assert!(!outcomes.contains(&VoiceOutcome::Allow), "{outcomes:?}");
    assert!(!outcomes.contains(&VoiceOutcome::Confirm), "{outcomes:?}");
}

#[tokio::test]
async fn approval_with_dotted_program_keeps_yes() {
    // an approval whose key is a dotted program path is still an approval: yes allows it once
    let line = Line::with(&[("yes", 3_500)]);
    let (bridge, _lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    let build = AskRequest {
        detail: "./build.sh".to_owned(),
        ..request("bash", "./build.sh", "bash `./build.sh`", false)
    };
    assert_eq!(bridge.ask(build).await, Answer::AllowOnce);
}

/// A voice line whose listening hangs while `hang` is set: a question dropped while it waits never ends by itself.
#[derive(Default)]
struct Hanging {
    hang: AtomicBool,
    clock: Mutex<u64>,
    waits: AtomicUsize,
    opens: AtomicUsize,
    closes: AtomicUsize,
}

impl VoiceLine for Hanging {
    fn status(&self, _status: &VoiceStatus) {}

    fn now_ms(&self) -> u64 {
        *lock(&self.clock)
    }

    fn open(&self) {
        self.opens.fetch_add(1, Ordering::SeqCst);
    }

    fn close(&self) {
        self.closes.fetch_add(1, Ordering::SeqCst);
    }

    fn say(&self, _text: &str) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            *lock(&self.clock) += 1_000;
            true
        })
    }

    fn tell(&self, _text: &str) {}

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
async fn dropped_question_closes_the_line_and_gives_back_the_turn() {
    // a question dropped while it waits for an answer must not hold the turn: the next question is asked and answered,
    // and the dropped one closed the line it had opened
    let line = Arc::new(Hanging::default());
    let (lines, sink) = logs();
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
    assert_eq!(line.opens.load(Ordering::SeqCst), 1, "the question opened the line");
    assert_eq!(line.closes.load(Ordering::SeqCst), 0);
    drop(dropped);
    assert_eq!(
        line.closes.load(Ordering::SeqCst),
        1,
        "dropping the question closes the line"
    );
    line.hang.store(false, Ordering::SeqCst);
    let next = bridge.ask(request("edit", "src", "edit `src/b.rs`", false)).await;
    assert_eq!(next, Answer::AllowOnce);
    assert_eq!(line.opens.load(Ordering::SeqCst), 2);
    assert_eq!(line.closes.load(Ordering::SeqCst), 2, "every opened line is closed");
    assert_eq!(
        outcomes_of(&lines),
        [VoiceOutcome::Allow],
        "only the answered question is logged"
    );
}

#[tokio::test]
async fn vm77_away_takes_no_voice_answer() {
    let line = Line::with(&[("accept", 500)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), true);
    let answer = bridge.ask(rm_question()).await;
    assert_eq!(answer, Answer::Deny);
    assert!(line.said().is_empty(), "nothing is read aloud while away");
    assert!(line.events().is_empty(), "the line is not even opened while away");
    assert!(lock(&lines).is_empty());
}

/// A voice line where away mode is turned on while the question listens: the utterance heard then is not acted on.
struct Flip {
    away: Arc<AtomicBool>,
    clock: Mutex<u64>,
    first: AtomicBool,
}

impl VoiceLine for Flip {
    fn status(&self, _status: &VoiceStatus) {}

    fn now_ms(&self) -> u64 {
        *lock(&self.clock)
    }

    fn open(&self) {}

    fn close(&self) {}

    fn say(&self, _text: &str) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            *lock(&self.clock) += 1_000;
            true
        })
    }

    fn tell(&self, _text: &str) {}

    fn wait_until(&self, at_ms: u64) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let mut clock = lock(&self.clock);
            *clock = (*clock).max(at_ms);
        })
    }

    fn next_utterance(&self, until_ms: u64) -> BoxFuture<'_, Option<Heard>> {
        if self.first.swap(false, Ordering::SeqCst) {
            self.away.store(true, Ordering::SeqCst);
            return Box::pin(async {
                Some(Heard {
                    text: "accept".to_owned(),
                    opened_ms: 3_000,
                    low_confidence: false,
                })
            });
        }
        *lock(&self.clock) = until_ms;
        Box::pin(async { None })
    }
}

#[tokio::test]
async fn away_mode_turned_on_mid_question_allows_nothing() {
    // away is checked again before an utterance is acted on: the accept heard while away is not an answer
    let away = Arc::new(AtomicBool::new(false));
    let line = Arc::new(Flip {
        away: Arc::clone(&away),
        clock: Mutex::new(0),
        first: AtomicBool::new(true),
    });
    let (lines, sink) = logs();
    let bridge = VoiceBridge::new(Arc::clone(&line) as Arc<dyn VoiceLine>, away, sink);
    let answer = bridge.ask(rm_question()).await;
    assert_eq!(
        answer,
        Answer::TimedOut(SIXTY_SECONDS),
        "nothing allowed: the question times out"
    );
    let outcomes = outcomes_of(&lines);
    assert_eq!(outcomes, [VoiceOutcome::Timeout], "{outcomes:?}");
}

#[tokio::test]
async fn vm74_destructive_question_takes_two_accepts() {
    let line = Line::with(&[("accept", 1_500), ("accept", 4_600)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    let answer = bridge.ask(rm_question()).await;
    assert_eq!(answer, Answer::AllowOnce, "two accepts run the command once");
    let said = line.said();
    assert_eq!(
        said.len(),
        2,
        "the question, then the read-back of what will happen: {said:?}"
    );
    assert!(said[0].contains("Delete build-cache"), "{said:?}");
    assert!(said[0].ends_with("Shall I run it?"), "{said:?}");
    assert!(said[1].contains("This will happen: Delete build-cache"), "{said:?}");
    assert_eq!(outcomes_of(&lines), [VoiceOutcome::Confirm, VoiceOutcome::Allow]);
}

#[tokio::test]
async fn accept_then_yes_is_a_re_ask_in_the_second_step() {
    let line = Line::with(&[("accept", 1_500), ("yes", 4_600)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(bridge.ask(rm_question()).await, Answer::TimedOut(SIXTY_SECONDS));
    let said = line.said();
    assert!(said[2].contains("The second answer is asked for."), "{said:?}");
    assert_eq!(
        outcomes_of(&lines),
        [VoiceOutcome::Confirm, VoiceOutcome::ReAsk, VoiceOutcome::Timeout]
    );
}

#[tokio::test]
async fn accept_then_silence_is_a_timeout() {
    let line = Line::with(&[("accept", 1_500)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(bridge.ask(rm_question()).await, Answer::TimedOut(SIXTY_SECONDS));
    assert_eq!(outcomes_of(&lines), [VoiceOutcome::Confirm, VoiceOutcome::Timeout]);
}

#[tokio::test]
async fn vm74_accept_then_reject_denies() {
    let line = Line::with(&[("accept", 1_500), ("reject", 4_600)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(bridge.ask(rm_question()).await, Answer::Deny);
    assert_eq!(outcomes_of(&lines), [VoiceOutcome::Confirm, VoiceOutcome::Deny]);
    assert!(line.said().last().expect("a line").starts_with("Denied: "));
}

#[tokio::test]
async fn vm78_two_re_asks_deny_across_both_steps() {
    // one re-ask before the first accept, one after it: the whole question has two, and it is denied
    let line = Line::with(&[("confirm delay", 1_500), ("accept", 4_600), ("confirm deleted", 7_000)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(bridge.ask(rm_question()).await, Answer::Deny);
    assert_eq!(
        outcomes_of(&lines),
        [VoiceOutcome::ReAsk, VoiceOutcome::Confirm, VoiceOutcome::Deny]
    );
    let said = line.said();
    assert!(said.last().expect("a line").starts_with("Denied: "), "{said:?}");
    assert!(said.last().expect("a line").contains("Two answers"), "{said:?}");
}

#[tokio::test]
async fn vm72_no_answer_times_out_and_logs_once() {
    let line = Line::with(&[]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    let answer = bridge.ask(request("edit", "edit", "edit `src/a.rs`", false)).await;
    assert_eq!(answer, Answer::TimedOut(SIXTY_SECONDS));
    assert_eq!(outcomes_of(&lines), [VoiceOutcome::Timeout]);
    assert!(line.said().last().expect("a line").contains("within 60 s"));
}

#[tokio::test]
async fn vm79_each_answer_logged_once_with_its_rule_and_no_words() {
    let line = Line::with(&[("accept", 1_500), ("accept", 4_600)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(bridge.ask(rm_question()).await, Answer::AllowOnce);
    let logs = lock(&lines);
    assert_eq!(logs.len(), 2, "the first accept and the decision");
    assert!(logs.iter().all(|l| l.rule == "rm.recursive-force-cwd-self"));
    assert_eq!(logs[0].outcome, VoiceOutcome::Confirm);
    assert_eq!(logs[1].outcome, VoiceOutcome::Allow);
    for log in logs.iter() {
        let written = format!("{log:?}");
        assert!(!written.contains("accept") && !written.contains("reject"), "{written}");
    }
}

#[tokio::test]
async fn approval_yes_and_session_offer() {
    let line = Line::with(&[("allow for this session", 3_500)]);
    let (bridge, _lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    let answer = bridge.ask(request("edit", "src", "edit `src/a.rs`", true)).await;
    assert_eq!(answer, Answer::AllowSession);
    // the question names no phrase: the session grant is only accepted where it is offered
    assert_eq!(line.said()[0], "edit `src/a.rs`. Is that all right?");
}

#[tokio::test]
async fn vm80_secret_third_try_allow_once_and_no_session() {
    let line = Line::with(&[("allow for this session", 1_500), ("allow once", 4_600)]);
    let (bridge, _lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    let secret = guard_request("secret.file", "cat .env", false);
    assert_eq!(bridge.ask(secret).await, Answer::AllowOnce);
    assert!(line.said()[1].contains("Say accept, or reject."), "{:?}", line.said());
}

#[tokio::test]
async fn f20_question_echo_is_not_an_answer() {
    // the question's own speech ends at 1 000 ms and listening opens at 1 300: its echo ("shall I run it") at 1 500 is
    // ignored, so the "no" said after the echo window decides
    let line = Line::with(&[("shall I run it", 1_500), ("no", 3_500)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(bridge.ask(rm_question()).await, Answer::Deny);
    assert_eq!(
        outcomes_of(&lines),
        [VoiceOutcome::NotTaken(HeardAs::Echo), VoiceOutcome::Deny],
        "the echo is neither an answer nor a re-ask"
    );
}

#[tokio::test]
async fn idle_bridge_holds_no_timer_without_a_pending_question() {
    // VM-190 to VM-196 (design 4.5): with no question pending the bridge waits on nothing; the timeout exists only as the
    // channel's wait inside a question
    let line = Line::with(&[("yes", 3_500)]);
    let (bridge, _lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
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

#[tokio::test]
async fn the_answer_returns_while_the_last_line_still_plays() {
    // a refused question returns at once: its last line is told, not waited for, and the line is closed before it
    let line = Line::with(&[("no", 1_500)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(bridge.ask(rm_question()).await, Answer::Deny);
    assert!(
        line.playing(),
        "the denial is still being spoken when the answer is returned"
    );
    let events = line.events();
    let close = events.iter().position(|e| e == "close").expect("the line is closed");
    let tell = events
        .iter()
        .position(|e| e.starts_with("tell:Denied: "))
        .expect("the denial is told");
    assert!(close < tell, "closed before the last line: {events:?}");
    assert_eq!(outcomes_of(&lines), [VoiceOutcome::Deny]);
}

/// A voice line whose first question gets no answer: it records what is said and until when a waiting question sleeps.
struct Busy {
    said: Mutex<Vec<String>>,
    waits: Mutex<Vec<u64>>,
    /// The utterances still to hear; with none left the line only listens.
    heard: Mutex<VecDeque<Heard>>,
}

impl VoiceLine for Busy {
    fn status(&self, _status: &VoiceStatus) {}

    fn now_ms(&self) -> u64 {
        5_000
    }

    fn open(&self) {}

    fn close(&self) {}

    fn say(&self, text: &str) -> BoxFuture<'_, bool> {
        lock(&self.said).push(text.to_owned());
        Box::pin(async { true })
    }

    fn tell(&self, text: &str) {
        lock(&self.said).push(text.to_owned());
    }

    fn wait_until(&self, at_ms: u64) -> BoxFuture<'_, ()> {
        lock(&self.waits).push(at_ms);
        Box::pin(tokio::task::yield_now())
    }

    fn next_utterance(&self, _until_ms: u64) -> BoxFuture<'_, Option<Heard>> {
        Box::pin(async {
            let heard = lock(&self.heard).pop_front();
            match heard {
                Some(heard) => Some(heard),
                None => std::future::pending().await,
            }
        })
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
    assert_eq!(
        *lock(&line.waits),
        [5_300],
        "a free line is taken at once: its one wait is for listening to open"
    );
    let mut second = bridge.ask(request("edit", "src", "edit `src/b.rs`", false));
    assert!(second.as_mut().poll(&mut cx).is_pending());
    let said = lock(&line.said).clone();
    assert!(said.len() == 1 && said[0].contains("src/a.rs"), "{said:?}");
    assert_eq!(*lock(&line.waits), [5_300, 5_100]);

    drop(first);
    lock(&line.heard).push_back(Heard {
        text: "yes".to_owned(),
        opened_ms: 9_000,
        low_confidence: false,
    });
    assert_eq!(second.await, Answer::AllowOnce);
    assert!(lock(&line.said)[1].contains("src/b.rs"));
}

/// A question the guard asks is a guard question, whatever its key: a "yes" must not allow it.
#[tokio::test]
async fn a_guard_rule_makes_it_a_guard_question() {
    let line = Line::with(&[("accept", 1_500), ("accept", 4_600)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    let req = guard_request("rm.recursive-force-cwd-self", "rm -rf x", false);
    assert_eq!(bridge.ask(req).await, Answer::AllowOnce);
    let logged: Vec<(String, VoiceOutcome)> = lock(&lines).iter().map(|l| (l.rule.clone(), l.outcome)).collect();
    let rule = "rm.recursive-force-cwd-self".to_owned();
    assert_eq!(
        logged,
        [(rule.clone(), VoiceOutcome::Confirm), (rule, VoiceOutcome::Allow)]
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
        let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
        let req = request("subagent", "model a/tiny", summary, false);
        assert_eq!(bridge.ask(req).await, Answer::AllowOnce, "{summary}");
        assert_eq!(lock(&lines)[0].rule, "approve", "{summary}");
    }
}

/// A shell approval of `command` (no guard rule): the summary and the detail as the approver builds them.
fn shell_request(command: &str) -> AskRequest {
    AskRequest {
        tool: "bash".to_owned(),
        pattern: command.split(' ').next().unwrap_or_default().to_owned(),
        summary: format!("bash `{command}`"),
        detail: command.to_owned(),
        offers_session: false,
        deny_focused: false,
        rule: None,
    }
}

/// A shell approval of a whole command line, as the approver keys it: the key is the whole text when the line is compound.
fn compound_request(command: &str) -> AskRequest {
    AskRequest {
        pattern: command.to_owned(),
        ..shell_request(command)
    }
}

/// Whether the bridge's answer to `req` is still pending once the bridge has run as far as it can without a timer.
async fn still_pending(bridge: &VoiceBridge, req: AskRequest) -> bool {
    tokio::select! {
        biased;
        _ = bridge.ask(req) => false,
        () = tokio::task::yield_now() => true,
    }
}

/// The first line a shell approval of `command` reads, with no answer (the line times out at once).
async fn first_line_of(command: &str) -> String {
    let line = Line::with(&[]);
    let (bridge, _lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    bridge.ask(shell_request(command)).await;
    line.said()[0].clone()
}

/// The commands that delete, reset or force-push, in every form the shell reader is to see (VM-74, operator 2026-12-31).
const DESTRUCTIVE_SHELL: &[&str] = &[
    "rm notes.txt",
    "/bin/rm notes.txt",
    "sudo rm -rf build",
    "rmdir empty",
    "unlink lock",
    "shred -u secret",
    "dd if=/dev/zero of=disk.img",
    "truncate -s 0 log.txt",
    "mkfs.ext4 /dev/sdb1",
    "find . -name '*.tmp' -delete",
    "find . -name x -exec rm {} ;",
    "git reset --hard",
    "git reset HEAD~1",
    "git clean -fd",
    "git push --force origin main",
    "git push -f origin main",
    "git push origin +main",
    "git push --mirror origin",
    "git push --delete origin old",
    "git push origin :old",
    "git -C repo push --force origin main",
    "xargs rm < list",
    "ls | xargs -I{} rm {}",
    "echo a && rm a",
    "cd x; rm y",
    "A=1 rm x",
    "env rm x",
    "sh -c 'rm notes.txt'",
    "bash -c \"git push --force\"",
    "echo $(rm a)",
    "rm a\nls",
    "\"rm\" notes.txt",
    "$CMD notes.txt",
    "echo 'unterminated",
];

/// The commands that do not: a file named like a program, a push without force, and the reads and builds of every day.
const PLAIN_SHELL: &[&str] = &[
    "rm.txt",
    "cat rm.txt",
    "ls -la",
    "git push origin main",
    "git status",
    "git log --oneline",
    "git diff HEAD",
    "echo rm",
    "cargo test -p spidair-voice",
    "find . -name '*.rs'",
    "find . -name *.rs",
    "ls *.rs",
    "grep -rn unlink src",
];

#[test]
fn shell_commands_that_delete_reset_or_force_push_are_destructive() {
    for command in DESTRUCTIVE_SHELL {
        assert!(shell_rule(command).is_some(), "{command:?} must be destructive");
    }
}

/// Destructive commands in the forms a `Kind::Command` check would miss: a subshell, a group, `if`, `for` and a negation.
#[test]
fn a_destructive_command_inside_a_compound_form_is_two_step() {
    for command in [
        "(rm x)",
        "{ rm x; }",
        "if true; then rm x; fi",
        "for f in a; do rm $f; done",
        "! rm x",
    ] {
        assert!(shell_rule(command).is_some(), "{command:?} must be destructive");
    }
}

#[test]
fn shell_commands_that_do_not_are_one_step() {
    for command in PLAIN_SHELL {
        assert_eq!(shell_rule(command), None, "{command:?} must stay a one-step approval");
    }
}

#[tokio::test]
async fn a_destructive_shell_approval_is_asked_as_destructive_and_takes_two_accepts() {
    let line = Line::with(&[("accept", 1_500), ("accept", 4_600)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(bridge.ask(shell_request("rm notes.txt")).await, Answer::AllowOnce);
    assert!(
        line.said()[0].starts_with("Delete notes.txt. This is a destructive command."),
        "{:?}",
        line.said()
    );
    assert_eq!(outcomes_of(&lines), [VoiceOutcome::Confirm, VoiceOutcome::Allow]);
    // logged under its rule, `approve`
    assert!(lock(&lines).iter().all(|l| l.rule == "approve"));
}

#[tokio::test]
async fn a_destructive_shell_approval_is_not_allowed_by_one_yes() {
    let line = Line::with(&[("yes", 1_500)]);
    let (bridge, _lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(
        bridge.ask(shell_request("git reset --hard")).await,
        Answer::TimedOut(SIXTY_SECONDS)
    );
    assert!(line.said()[1].contains("Say accept, or reject."), "{:?}", line.said());
}

#[tokio::test]
async fn a_plain_shell_approval_takes_one_yes() {
    let line = Line::with(&[("yes", 1_500)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(
        bridge.ask(shell_request("git push origin main")).await,
        Answer::AllowOnce
    );
    assert_eq!(line.said()[0], "bash `git push origin main`. Is that all right?");
    assert_eq!(outcomes_of(&lines), [VoiceOutcome::Allow]);
}

#[tokio::test]
async fn the_read_out_names_the_verb_of_the_command() {
    assert!(first_line_of("rm notes.txt").await.starts_with("Delete notes.txt."));
    assert!(
        first_line_of("git push --force origin main")
            .await
            .starts_with("Push with force to origin and main.")
    );
    assert!(
        first_line_of("git push --delete origin old")
            .await
            .starts_with("Delete on the remote origin and old.")
    );
    assert!(
        first_line_of("git reset --hard")
            .await
            .starts_with("Reset the repository, discarding changes in")
    );
    assert!(
        first_line_of("git clean -fd")
            .await
            .starts_with("Delete what the command on screen names.")
    );
    assert!(
        first_line_of("sudo rm -rf build")
            .await
            .starts_with("Delete what the command on screen names.")
    );
    assert!(
        first_line_of("dd if=/dev/zero of=disk.img")
            .await
            .starts_with("Write to a device, with")
    );
    assert!(
        first_line_of("bash -c 'rm x'")
            .await
            .starts_with("Delete what the command on screen names.")
    );
}

#[tokio::test]
async fn a_command_that_cannot_be_read_says_it_may_be_destructive_and_does_not_claim_to_know() {
    for command in ["echo 'unterminated", "$CMD notes.txt", "sh notes.sh"] {
        assert_eq!(
            first_line_of(command).await,
            "This command could not be read, so it may be destructive. Shall I run it?",
            "{command:?}"
        );
    }
}

// Review findings 2, 4, 5, 7 and 8 (operator 2026-12-31): each is a regression test.

/// Finding 2: the guard rule is the request's, never read from the text of the call. A command that starts like a guard key
/// (a dotted word, then `bash`) is a shell approval; its `rm` takes two accepts, logged as `approve`.
#[tokio::test]
async fn f2_a_command_text_names_no_guard_rule() {
    let line = Line::with(&[("accept", 1_500), ("accept", 4_600)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(
        bridge.ask(compound_request("secret.x bash x; rm notes.txt")).await,
        Answer::AllowOnce
    );
    assert_eq!(outcomes_of(&lines), [VoiceOutcome::Confirm, VoiceOutcome::Allow]);
    assert!(lock(&lines).iter().all(|l| l.rule == "approve"), "{:?}", lock(&lines));
}

/// Finding 2: a guard rule `secret.*` whose command is destructive is asked as destructive (two accepts), logged under its
/// own rule.
#[tokio::test]
async fn f2_a_secret_rule_with_a_destructive_command_takes_two_accepts() {
    let line = Line::with(&[("accept", 1_500), ("accept", 4_600)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    let req = guard_request("secret.read", "cat secret.txt; rm notes.txt", true);
    assert_eq!(bridge.ask(req).await, Answer::AllowOnce);
    assert_eq!(outcomes_of(&lines), [VoiceOutcome::Confirm, VoiceOutcome::Allow]);
    assert!(
        lock(&lines).iter().all(|l| l.rule == "secret.read"),
        "{:?}",
        lock(&lines)
    );
}

/// Finding 2, the twin: a secret rule over a plain command keeps its one accept (the third try, no session).
#[tokio::test]
async fn f2_a_secret_rule_alone_keeps_its_third_try() {
    let line = Line::with(&[("accept", 1_500)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    let req = guard_request("secret.read", "cat secret.txt", false);
    assert_eq!(bridge.ask(req).await, Answer::AllowOnce);
    assert_eq!(outcomes_of(&lines), [VoiceOutcome::Allow]);
}

/// Finding 2: a backtick in the command does not cut it. The command after `cat` is still read, so its `rm` takes two accepts.
#[tokio::test]
async fn f2_a_backtick_in_the_command_does_not_cut_it() {
    let line = Line::with(&[("accept", 1_500), ("accept", 4_600)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    let req = guard_request("secret.read", "cat `which x`; rm notes.txt", false);
    assert_eq!(bridge.ask(req).await, Answer::AllowOnce);
    assert_eq!(outcomes_of(&lines), [VoiceOutcome::Confirm, VoiceOutcome::Allow]);
}

/// Finding 4: a read-back that is not played to its end, twice, gives the question up: the line is closed, nothing after it
/// is taken, and the question stays pending so the screen decides.
#[tokio::test]
async fn f4_a_read_back_not_played_twice_gives_the_question_up() {
    // the question is played; the read-back of the first accept is said, and said again, and neither is played to its end
    let line = Line::scripted(&[("accept", 1_500), ("accept", 4_600)], &[true, false, false]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert!(
        still_pending(&bridge, rm_question()).await,
        "the question stays pending"
    );
    assert!(line.events().iter().any(|e| e == "close"), "{:?}", line.events());
    assert_eq!(line.heard_left(), 1, "the second accept is not taken");
    assert_eq!(outcomes_of(&lines), [VoiceOutcome::Confirm]);
}

/// Finding 4: a question whose own line is not played twice gives up in the same way, and takes no answer.
#[tokio::test]
async fn f4_a_question_not_played_twice_gives_up_and_takes_no_answer() {
    let line = Line::scripted(&[("yes", 1_500)], &[false, false]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert!(still_pending(&bridge, request("edit", "src", "edit `src/a.rs`", false)).await);
    assert!(line.events().iter().any(|e| e == "close"), "{:?}", line.events());
    assert_eq!(line.heard_left(), 1, "the yes is not taken");
    assert!(lock(&lines).is_empty());
}

/// Finding 4, the twin: a read-back that fails once and then plays is said again, and the second accept allows the command.
#[tokio::test]
async fn f4_a_read_back_that_fails_once_then_plays_works() {
    let line = Line::scripted(&[("accept", 1_500), ("accept", 4_600)], &[true, false, true]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(bridge.ask(rm_question()).await, Answer::AllowOnce);
    assert_eq!(outcomes_of(&lines), [VoiceOutcome::Confirm, VoiceOutcome::Allow]);
    let read_backs = line
        .said()
        .iter()
        .filter(|s| s.starts_with("This will happen: "))
        .count();
    assert_eq!(read_backs, 2, "{:?}", line.said());
}

/// Finding 5: the commands that run a command line given as an argument are read through it, and the harmless twins are not.
#[test]
fn f5_a_command_line_given_to_a_wrapper_is_read() {
    for command in [
        "eval \"rm notes.txt\"",
        "eval rm notes.txt",
        "env -S 'rm notes.txt'",
        "env --split-string='rm notes.txt'",
        "parallel 'rm {}' ::: a",
    ] {
        assert_eq!(
            shell_rule(command),
            Some("rm.approval"),
            "{command:?} must be destructive"
        );
    }
    for command in [
        "eval \"echo hi\"",
        "env -S 'ls -la'",
        "parallel 'echo {}' ::: a",
        "sudo -u root ls",
    ] {
        assert_eq!(shell_rule(command), None, "{command:?} must stay a one-step approval");
    }
}

/// Finding 5: a word the reader cannot know where a wrapper's program can stand is doubt, and so is a command line that cannot
/// be read.
#[test]
fn f5_an_unknown_word_behind_a_wrapper_is_doubt() {
    for command in ["sudo -u root $CMD", "eval \"$CMD\"", "env FOO=$X ls", "sudo \"rm x"] {
        assert_eq!(shell_rule(command), Some("shell.unparsed"), "{command:?}");
    }
}

/// Finding 5, through the bridge: `eval "rm notes.txt"` takes two accepts.
#[tokio::test]
async fn f5_eval_of_a_quoted_command_takes_two_accepts() {
    let line = Line::with(&[("accept", 1_500), ("accept", 4_600)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(
        bridge.ask(compound_request("eval \"rm notes.txt\"")).await,
        Answer::AllowOnce
    );
    assert_eq!(outcomes_of(&lines), [VoiceOutcome::Confirm, VoiceOutcome::Allow]);
}

/// Finding 7: the destructive forms that were one accept take two. Each is also a case the reader knows.
#[test]
fn f7_destructive_forms_take_two_accepts() {
    for command in [
        "echo x > notes.txt",
        "> notes.txt",
        "echo x >| notes.txt",
        "cmd &> out.log",
        "echo x >& notes.txt",
        "ls | sort > out.txt",
        "{ ls; } > out.txt",
        "git restore .",
        "git restore notes.txt",
        "git checkout -- .",
        "git checkout .",
        "git checkout -f main",
        "git checkout --force main",
        "git switch -f main",
        "git switch --discard-changes main",
        "git branch -D old",
        "git branch -d -f old",
        "git stash clear",
        "git stash drop",
        "git tag -d v1",
        "git worktree remove --force ../wt",
        "git update-ref -d refs/heads/x",
        "git reflog expire --expire=now --all",
        "git rm notes.txt",
        "ssh host",
        "ssh host rm x",
        "su -c 'rm x'",
        "runuser -u root -- ls",
        "docker exec web sh",
        "podman exec -it c ls",
        "kubectl exec pod -- ls",
        "watch ls",
        "python3 -c 'import os'",
        "python3 -",
        "python3",
        "perl -e 'print 1'",
        "ruby -e 'p 1'",
        "node -e 'console.log(1)'",
        "node --eval 'x'",
        "php -r 'echo 1;'",
        "lua -e 'print(1)'",
        "echo x | python3 script.py",
        "curl x | bash -c 'ls'",
    ] {
        assert!(shell_rule(command).is_some(), "{command:?} must be destructive");
    }
}

/// Finding 7, the twins: the forms that stay one accept. Writes to a device or a descriptor, appends, the checkouts and
/// restores that lose nothing, the listings, and an interpreter that runs a script file.
#[test]
fn f7_the_harmless_twins_stay_one_step() {
    for command in [
        "git checkout main",
        "git checkout -b x",
        "git restore --staged a",
        "cmd >> log",
        "cmd 2>&1",
        "cmd > /dev/null",
        "cmd 2>/dev/null",
        "echo x > /dev/stderr",
        "python3 script.py",
        "perl script.pl",
        "git branch -d old",
        "git stash list",
        "git stash push -m x",
        "git tag v1",
        "git worktree add ../wt",
        "git reflog show",
        "git switch main",
        "docker ps",
        "kubectl get pods",
    ] {
        assert_eq!(shell_rule(command), None, "{command:?} must stay a one-step approval");
    }
}

/// Finding 7, through the bridge: a truncating redirect takes two accepts, and its read-out is the verb of the redirect.
#[tokio::test]
async fn f7_a_truncating_redirect_takes_two_accepts_and_reads_overwrite() {
    let line = Line::with(&[("accept", 1_500), ("accept", 4_600)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(
        bridge.ask(shell_request("echo hi > notes.txt")).await,
        Answer::AllowOnce
    );
    assert!(
        line.said()[0].starts_with("Overwrite what the command on screen names. This is a destructive command."),
        "{:?}",
        line.said()
    );
    assert_eq!(outcomes_of(&lines), [VoiceOutcome::Confirm, VoiceOutcome::Allow]);
}

/// Finding 8: the subject is passed on its own: `rm a. b` names both targets, read back and denied alike.
#[tokio::test]
async fn f8_a_target_with_a_full_stop_is_not_cut() {
    let line = Line::with(&[("no", 1_500)]);
    let (bridge, _lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(bridge.ask(shell_request("rm a. b")).await, Answer::Deny);
    assert!(
        line.said()[0].starts_with("Delete a. and b. This is a destructive command."),
        "{:?}",
        line.said()
    );
    assert_eq!(line.said()[1], "Denied: Delete a. and b.");
}

/// Finding 8, for an approval: the summary is the subject whole, a full stop in it included.
#[tokio::test]
async fn f8_an_approval_subject_is_the_whole_summary() {
    let line = Line::with(&[("no", 1_500)]);
    let (bridge, _lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(
        bridge.ask(request("edit", "src", "edit `a. b`", false)).await,
        Answer::Deny
    );
    assert_eq!(line.said()[1], "Denied: edit `a. b`.");
}

/// Finding 2, the backtick in a shell approval: the whole detail is read, backticks and all.
#[tokio::test]
async fn f2_a_shell_approval_reads_its_whole_command() {
    let line = Line::with(&[("yes", 1_500)]);
    let (bridge, lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
    assert_eq!(
        bridge.ask(compound_request("echo `date` && rm -rf b")).await,
        Answer::TimedOut(SIXTY_SECONDS)
    );
    assert!(
        line.said()[0].starts_with("Delete what the command on screen names."),
        "{:?}",
        line.said()
    );
    assert_eq!(outcomes_of(&lines).last(), Some(&VoiceOutcome::Timeout));
}

/// A word with whitespace in it, as an argument of a wrapper, is read as a command line only when that reads as a
/// destructive one: the words after it are still read (`find -name 'a b' -exec rm {} ;`).
#[test]
fn a_whitespace_argument_that_reads_as_nothing_does_not_end_the_search() {
    for command in [
        "find . -name 'a b' -exec rm {} ;",
        "xargs -d ' ' rm",
        "sudo -p 'pass word' rm x",
    ] {
        assert_eq!(
            shell_rule(command),
            Some("rm.approval"),
            "{command:?} must be destructive"
        );
    }
}

/// `find`'s exec actions run what follows them: a word that cannot be read there is doubt, and a plain one is not.
#[test]
fn find_exec_followed_by_an_unknown_word_is_doubt() {
    for command in [
        "find . -exec ls $X ;",
        "find . -execdir ls 'a (b' ;",
        "find . -ok ls *.rs ;",
        "find . -okdir ls $X +",
    ] {
        assert_eq!(shell_rule(command), Some("shell.unparsed"), "{command:?}");
    }
    for command in ["find . -exec ls -la {} \\;", "find . -name x -exec ls {} +"] {
        assert_eq!(shell_rule(command), None, "{command:?} must stay a one-step approval");
    }
}

/// Checkout of paths without `--` is two-step: several words, a word that may be a path, or the path options.
#[test]
fn git_checkout_and_switch_of_paths_are_destructive() {
    for command in [
        "git checkout HEAD notes.txt",
        "git checkout notes.txt",
        "git checkout src/main.rs",
        "git checkout v1.0",
        "git checkout *.rs",
        "git checkout HEAD:notes.txt",
        "git checkout --ours a",
        "git checkout --theirs a",
        "git checkout -p",
        "git checkout --patch",
        "git checkout --pathspec-from-file=list",
        "git checkout -B main",
        "git switch -C main",
        "git branch -M old new",
        "git branch -C old new",
        "git branch -m --force old new",
    ] {
        assert!(shell_rule(command).is_some(), "{command:?} must be destructive");
    }
}

/// Checkout of a branch stays one-step: one plain word that is a name, a new branch, a start point, a track.
#[test]
fn git_checkout_of_a_branch_stays_one_step() {
    for command in [
        "git checkout main",
        "git checkout -",
        "git checkout",
        "git checkout -b x",
        "git checkout -b x main",
        "git checkout --track origin/x",
        "git checkout --orphan new",
        "git switch main",
        "git branch -m old new",
        "git branch -d old",
    ] {
        assert_eq!(shell_rule(command), None, "{command:?} must stay a one-step approval");
    }
}

/// A word the reader cannot know in a git subcommand that loses work may hide an option or a path: doubt.
#[test]
fn an_unknown_word_in_a_git_subcommand_is_doubt() {
    for command in ["git checkout $B", "git stash $X", "git branch -D $B", "git restore $F"] {
        assert_eq!(shell_rule(command), Some("shell.unparsed"), "{command:?}");
    }
}

/// The checkout read-out names no target unless it is certainly a path (after `--`).
#[tokio::test]
async fn the_checkout_read_out_names_only_certain_paths() {
    assert!(
        first_line_of("git checkout HEAD notes.txt")
            .await
            .starts_with("Discard the changes in what the command on screen names.")
    );
    assert!(
        first_line_of("git checkout -f main")
            .await
            .starts_with("Discard the changes in what the command on screen names.")
    );
    assert!(
        first_line_of("git checkout -- notes.txt")
            .await
            .starts_with("Discard the changes in notes.txt.")
    );
}

/// Second review, A, B and C: an option before the command text, an appending assignment, and the other programs that run a
/// command they are given.
#[test]
fn second_review_command_strings_take_two_accepts() {
    for command in [
        "eval -- \"rm notes.txt\"",
        "bash -c -- 'rm notes.txt'",
        "bash -c -e 'rm notes.txt'",
        "bash -c - 'rm notes.txt'",
        "bash -c + 'rm notes.txt'",
        "setarch x86_64 rm notes.txt",
        "fakeroot rm notes.txt",
        "chronic rm notes.txt",
        "fd notes -x rm",
        "python3 -m timeit \"__import__('os').system('rm notes.txt')\"",
        "bash -c -o pipefail 'rm notes.txt'",
        "bash notes.sh -c ls",
        "A+=1 rm notes.txt",
        "trap 'rm notes.txt' EXIT",
        "flock lock rm notes.txt",
        "flock lock -c 'rm notes.txt'",
        "env '-Srm' notes.txt",
        "env -S 'rm\\_notes.txt'",
        "awk 'BEGIN{system(\"rm notes.txt\")}'",
        "sed '1e rm notes.txt' a",
        "git -c alias.x='!rm notes.txt' x",
        "git rebase -x 'rm notes.txt' main",
        "git submodule foreach 'rm notes.txt'",
        "tar -cf a.tar a --checkpoint-action=exec='rm notes.txt'",
        "GIT_PAGER='rm notes.txt' git log",
        "tmux new 'rm notes.txt'",
        ". notes.sh",
    ] {
        assert!(shell_rule(command).is_some(), "{command:?} must be destructive");
    }
    for command in [
        "bash -c 'ls'",
        "bash -euo pipefail -c ls",
        "bash -c -- ls",
        "eval -- ls",
        "trap - EXIT",
        "flock lock ls",
        "env -i ls",
        "git -c user.name=x commit -m y",
        "tar -xf a.tar",
    ] {
        assert_eq!(shell_rule(command), None, "{command:?} must stay a one-step approval");
    }
}

/// Each command takes the rule next to it (`None`: one accept is enough).
fn assert_shell_rules(table: &[(&str, Option<&str>)]) {
    for (command, rule) in table {
        assert_eq!(shell_rule(command), *rule, "{command}");
    }
}

const UNREAD: Option<&str> = Some("shell.unparsed");

/// `ls` behind `count` nested substitutions, which is `count` levels deep.
fn nested(count: usize) -> String {
    format!("{}ls{}", "echo $(".repeat(count), ")".repeat(count))
}

#[test]
fn every_way_into_a_command_counts_towards_the_depth_limit() {
    assert_eq!(shell_rule(&nested(8)), None);
    assert_eq!(shell_rule(&nested(9)), UNREAD);
    assert_eq!(shell_rule(&format!("{}ls", "eval ".repeat(8))), None);
    assert_eq!(shell_rule(&format!("{}ls", "eval ".repeat(9))), UNREAD);
    // one level in, then eight substitutions
    for command in [
        format!("A='{}' ls", nested(8)),
        format!("sh -c '{}'", nested(8)),
        format!("trap '{}' EXIT", nested(8)),
        format!("env -S'sh -c \"{}ls\"'", "eval ".repeat(7)),
        format!("timeout 1 '{}'", nested(8)),
        format!("sudo {}ls", "eval ".repeat(8)),
    ] {
        assert_eq!(shell_rule(&command), UNREAD, "{command}");
    }
}

#[test]
fn only_a_name_and_an_equals_sign_is_an_assignment() {
    assert_shell_rules(&[
        ("A_1=c rm x", Some("rm.approval")),
        ("a-b=c rm x", None),
        ("=c rm x", None),
    ]);
}

#[test]
fn a_command_given_by_an_option_takes_two_accepts() {
    assert_shell_rules(&[
        ("flock f --command=ls", UNREAD),
        ("flock f -crm", UNREAD),
        ("flock f -c ls", None),
        ("flock f ls", None),
        ("rsync -a --delete a/ b/", UNREAD),
        ("rsync -a a/ b/", None),
    ]);
}

#[test]
fn env_split_string_takes_two_accepts_when_its_text_is_not_understood() {
    assert_shell_rules(&[
        // env turns `\_` into a space: this runs `rm x`
        (r"env --split-string 'rm\_x'", UNREAD),
        (r"env --split-string='rm\_x'", UNREAD),
        (r"env -S 'rm\_x'", UNREAD),
        ("env --split-string 'ls'", None),
        ("env --split-string 'rm x'", Some("rm.approval")),
        ("env --split ls", UNREAD),
        ("env -iS ls", UNREAD),
        ("env --unset=S ls", None),
        ("env A=1 ls", None),
        // the text attached to `-S` is not read a second time as a word of its own
        ("env -Seval ls", None),
    ]);
}

#[test]
fn a_shell_text_and_a_trap_action_are_read() {
    assert_shell_rules(&[
        ("sh -c ls", None),
        ("sh -cz ls", UNREAD),
        ("sh -c \"$X\"", UNREAD),
        // the lone `-` ends the options: `-c` is then the script
        ("bash - -c ls", UNREAD),
        ("trap 'rm x' EXIT", Some("rm.approval")),
        ("trap ls EXIT", None),
        ("trap -x EXIT", UNREAD),
        ("eval ls", None),
        ("eval -x ls", UNREAD),
    ]);
}

#[test]
fn find_fd_and_container_tools_take_two_accepts_when_they_run_or_remove() {
    assert_shell_rules(&[
        ("docker ps", None),
        ("docker exec c ls", UNREAD),
        ("echo exec", None),
        ("find . -delete", Some("find.delete")),
        ("find -delete", Some("find.delete")),
        ("foo -delete", None),
        ("python3 -m pytest", None),
        ("python3 -m timeit x", UNREAD),
        ("find a b c -name x -exec $CMD ';'", UNREAD),
        ("fd -x rm", UNREAD),
        ("fd notes", None),
        ("grep -x notes f", None),
    ]);
}

#[test]
fn git_takes_two_accepts_only_in_the_forms_that_run_or_lose_something() {
    assert_shell_rules(&[
        ("git -c alias.st=status st", UNREAD),
        ("git -c core.pager=less log", UNREAD),
        ("git -c pager.log='!less' log", UNREAD),
        ("git -c \"$X\" log", UNREAD),
        ("git -c user.name=me log", None),
        ("git -C dir reset --hard", Some("git.reset-hard")),
        ("git --no-pager reset --hard", Some("git.reset-hard")),
        ("git branch -c -f x y", Some("git.move-branch")),
        ("git branch --copy --force x y", Some("git.move-branch")),
        ("git $SUB", UNREAD),
        ("git submodule foreach ls", UNREAD),
        ("git submodule status", None),
        ("git filter-branch", UNREAD),
        ("git for-each-repo --config=x ls", UNREAD),
        ("git bisect run ls", UNREAD),
        ("git bisect start", None),
        ("git difftool -x ls", UNREAD),
        ("git mergetool --extcmd=ls", UNREAD),
        ("git difftool", None),
        ("git rebase -x ls main", UNREAD),
        ("git rebase --exec=ls main", UNREAD),
        ("git rebase topix", None),
        ("git rebase --no-fixup-x main", None),
        ("git push origin feature", None),
        ("git push --follow-tags", None),
        ("git push -f", Some("git.push-force")),
        ("git restore -S a", None),
        ("git restore --staged a", None),
        ("git restore --staged -W a", Some("git.restore")),
        ("git restore --staged --worktree a", Some("git.restore")),
        ("git switch main", None),
        ("git switch -f main", Some("git.switch")),
        ("git switch -C main", Some("git.switch")),
        ("git switch --force main", Some("git.switch")),
        ("git switch --force-create main", Some("git.switch")),
        ("git switch --discard-changes main", Some("git.switch")),
        ("git branch -d x", None),
        ("git branch -f x", None),
        ("git branch -m x y", None),
        ("git branch -m -f x y", Some("git.move-branch")),
        ("git branch -d -f x", Some("git.branch")),
        ("git worktree remove x", None),
        ("git worktree add --force x", None),
        ("git worktree remove -f x", Some("git.worktree")),
    ]);
}

#[tokio::test]
async fn a_checkout_read_out_names_only_the_paths_of_a_plain_command() {
    for (command, named) in [
        ("git checkout -- notes.txt", "Discard the changes in notes.txt."),
        (
            "git checkout -- 'my notes.txt'",
            "Discard the changes in what the command on screen names.",
        ),
    ] {
        let line = Line::with(&[("reject", 1_500)]);
        let (bridge, _lines) = bridge_over(&(Arc::clone(&line) as Arc<dyn VoiceLine>), false);
        bridge.ask(guard_request("git.checkout", command, false)).await;
        let said = line.said();
        assert!(said[0].starts_with(named), "{command}: {said:?}");
    }
}

#[tokio::test]
async fn the_screen_is_told_the_step_the_phase_and_why_an_accept_was_not_taken() {
    // the first accept began while the question was read (0 ms), the next two after each listening opened
    let line = Line::with(&[("accept", 0), ("accept", 2_000), ("accept", 4_000)]);
    let (lines, sink) = logs();
    let bridge = VoiceBridge::new(line.clone(), Arc::new(AtomicBool::new(false)), sink);
    let answer = bridge
        .ask(guard_request("git.reset-hard", "git reset --hard", false))
        .await;
    assert_eq!(answer, Answer::AllowOnce);
    let told: Vec<(VoicePhase, bool, Option<HeardAs>)> = lock(&line.statuses)
        .iter()
        .map(|s| (s.phase, s.second, s.heard.as_ref().map(|(_, why)| *why)))
        .collect();
    assert!(lock(&line.statuses).iter().all(|s| s.two_step));
    let early = Some(HeardAs::NotListening);
    assert_eq!(
        told,
        [
            (VoicePhase::Reading, false, None),
            (VoicePhase::Listening, false, None),
            (VoicePhase::Listening, false, early),
            (VoicePhase::ReadingBack, true, Some(HeardAs::FirstAccept)),
            (VoicePhase::Listening, true, Some(HeardAs::FirstAccept)),
        ]
    );
    assert_eq!(
        outcomes_of(&lines),
        [
            VoiceOutcome::NotTaken(HeardAs::NotListening),
            VoiceOutcome::Confirm,
            VoiceOutcome::Allow
        ]
    );
}
