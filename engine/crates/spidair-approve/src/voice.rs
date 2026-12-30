//! The voice answer to an approval question (design 10.1 to 10.3): the question is read by the voice line, then listened
//! for, and each utterance is judged against the closed set of the question (in `spidair-voice`). One question at a time
//! per bridge (a second question of the turn waits for the first). While away mode is on no question is answered by voice
//! (VM-77). Every voice answer is logged once through the sink, with its rule and outcome and never its words (VM-79).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use spidair_types::BoxFuture;
use spidair_voice::answer::{Ask, Destructive, Pick, ask_for_rule, set_for};
use spidair_voice::question::{
    ANSWER_WINDOW_MS, Heard, Outcome, Question, Step, Ticket, Turn, approval_text, destructive_text, secret_text,
};

use crate::{Answer, AskBridge, AskRequest};

/// The voice channel the bridge speaks and listens on. The helper and the TUI implement it; the bridge only sees these
/// calls. Times are on the channel's clock, in ms.
pub trait VoiceLine: Send + Sync {
    /// The channel's clock now.
    fn now_ms(&self) -> u64;
    /// Speaks `text`; resolves when its audio has ended (or was stopped).
    fn say(&self, text: &str) -> BoxFuture<'_, ()>;
    /// Resolves at `at_ms` on the channel's clock.
    fn wait_until(&self, at_ms: u64) -> BoxFuture<'_, ()>;
    /// The next utterance captured before `until_ms`, or `None` when that time passes first.
    fn next_utterance(&self, until_ms: u64) -> BoxFuture<'_, Option<Heard>>;
}

/// What one voice answer came to (VM-79).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceOutcome {
    /// Allowed.
    Allow,
    /// Denied.
    Deny,
    /// Not an answer; the question asks again.
    ReAsk,
    /// No answer within the window.
    Timeout,
}

/// One voice answer for `spidair.log`: the rule id, the call's key text (hashed by the writer, never written), the
/// outcome and the time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceLog {
    /// The guard rule id, or `approve` for an approval question.
    pub rule: String,
    /// The call's key text (tool and command).
    pub command: String,
    /// The outcome.
    pub outcome: VoiceOutcome,
    /// When, in ms on the channel's clock.
    pub at_ms: u64,
}

/// Where voice answers are logged.
pub type LogSink = Arc<dyn Fn(VoiceLog) + Send + Sync>;

/// How often a question waiting for its turn looks again, in ms.
const TURN_POLL_MS: u64 = 100;

/// The voice channel as an [`AskBridge`]: one question at a time, read aloud, answered from the closed sets.
pub struct VoiceBridge {
    line: Arc<dyn VoiceLine>,
    away: Arc<AtomicBool>,
    log: LogSink,
    turn: Mutex<Turn>,
}

impl VoiceBridge {
    /// A bridge over `line`. While `away` is set, no question is answered by voice (VM-77).
    #[must_use]
    pub fn new(line: Arc<dyn VoiceLine>, away: Arc<AtomicBool>, log: LogSink) -> Self {
        Self {
            line,
            away,
            log,
            turn: Mutex::new(Turn::default()),
        }
    }

    fn turn(&self) -> std::sync::MutexGuard<'_, Turn> {
        self.turn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn record(&self, rule: &str, command: &str, outcome: VoiceOutcome) {
        (self.log)(VoiceLog {
            rule: rule.to_owned(),
            command: command.to_owned(),
            outcome,
            at_ms: self.line.now_ms(),
        });
    }

    /// Reads `text` aloud, then opens listening when its audio has ended.
    async fn speak(&self, question: &Question, text: &str) {
        self.line.say(text).await;
        question.audio_ended(self.line.now_ms());
    }

    async fn run(&self, req: AskRequest) -> Answer {
        if self.away.load(Ordering::SeqCst) {
            return Answer::Deny;
        }
        let guard = guard_rule_of(&req);
        let rule = guard.clone().unwrap_or_else(|| "approve".to_owned());
        // a guard question is never an approval: an unrecognised rule is asked as a destructive command (VM-74)
        let ask = match &guard {
            Some(guard) => ask_for_rule(guard).unwrap_or(Ask::Destructive(Destructive::Command)),
            None => Ask::Approval {
                session: req.offers_session,
            },
        };
        let command = command_of(&req);
        let text = question_text(&req, ask, &rule, &command);
        let subject = text
            .split(". ")
            .next()
            .unwrap_or(&text)
            .trim_end_matches('.')
            .to_owned();
        let question = Question::new(&text, &subject, set_for(ask));
        let ticket = self.turn().ticket();
        // the place in the line is given back however this future ends, so a dropped question cannot hold the line
        let _seat = Seat {
            turn: &self.turn,
            ticket,
        };
        while !self.turn().try_start(ticket) {
            let now = self.line.now_ms();
            self.line.wait_until(now + TURN_POLL_MS).await;
        }
        self.converse(&question, &rule, &req.pattern, &text).await
    }

    /// Reads the question, then judges each utterance until the question is decided.
    async fn converse(&self, question: &Question, rule: &str, command: &str, text: &str) -> Answer {
        self.speak(question, text).await;
        loop {
            let deadline = question
                .deadline()
                .unwrap_or_else(|| self.line.now_ms() + ANSWER_WINDOW_MS);
            let step = match self.line.next_utterance(deadline).await {
                Some(heard) => question.utterance(&heard),
                None => question.tick(deadline),
            };
            match step {
                Step::Ignored => {}
                Step::ReAsk { line } => {
                    self.record(rule, command, VoiceOutcome::ReAsk);
                    self.speak(question, &line).await;
                }
                Step::Decided { outcome, line } => return self.finish(rule, command, outcome, &line).await,
            }
        }
    }
}

impl VoiceBridge {
    /// Logs the decided question, speaks its last line (when it has one) and returns the answer.
    async fn finish(&self, rule: &str, command: &str, outcome: Outcome, line: &str) -> Answer {
        let voice = match outcome {
            Outcome::Allow(_) => VoiceOutcome::Allow,
            Outcome::Deny => VoiceOutcome::Deny,
            Outcome::Timeout => VoiceOutcome::Timeout,
        };
        self.record(rule, command, voice);
        if !line.is_empty() {
            self.line.say(line).await;
        }
        answer_of(outcome)
    }
}

impl AskBridge for VoiceBridge {
    fn ask(&self, req: AskRequest) -> BoxFuture<'_, Answer> {
        Box::pin(async move { self.run(req).await })
    }
}

/// A place in the turn's line, held by a question's future. When the future ends, or is dropped part way, the place is
/// given back, so the questions after it go on.
struct Seat<'a> {
    turn: &'a Mutex<Turn>,
    ticket: Ticket,
}

impl Drop for Seat<'_> {
    fn drop(&mut self) {
        self.turn
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .finish(self.ticket);
    }
}

/// The answer the approver acts on for a decided question. Only the approval picks allow: the thinking and cache-bust
/// picks ("keep the level", "not yet", ...) are not answers to a tool call and deny it (VM-81).
fn answer_of(outcome: Outcome) -> Answer {
    match outcome {
        Outcome::Allow(Pick::Once) => Answer::AllowOnce,
        Outcome::Allow(Pick::Session) => Answer::AllowSession,
        Outcome::Allow(_) | Outcome::Deny => Answer::Deny,
        Outcome::Timeout => Answer::TimedOut(Duration::from_millis(ANSWER_WINDOW_MS)),
    }
}

/// The command guard's rule of a question, or `None` for an approval. The guard asks with the pattern `rule tool
/// command` (the rule id first, then the tool) and the summary ``tool `subject` (rule)``. Either marks a guard question:
/// a dotted first word followed by the tool, or a summary ending in a dotted rule id in brackets. An approval's pattern
/// (a program, a folder, a tool name) is one word, or a command text that does not start with the tool.
fn guard_rule_of(req: &AskRequest) -> Option<String> {
    let mut words = req.pattern.split(' ');
    let first = words.next().unwrap_or_default();
    if first.contains('.') && words.next() == Some(req.tool.as_str()) {
        return Some(first.to_owned());
    }
    summary_rule(&req.summary)
}

/// The dotted rule id a summary ends with, in brackets: ``bash `rm x` (rm.recursive-force-cwd-self)``.
fn summary_rule(summary: &str) -> Option<String> {
    let inner = summary.strip_suffix(')')?;
    let (_, rule) = inner.rsplit_once(" (")?;
    (rule.contains('.') && !rule.contains(char::is_whitespace)).then(|| rule.to_owned())
}

/// The command as the summary shows it, between its backticks (`bash `rm -rf x` (rule)`), else the key pattern.
fn command_of(req: &AskRequest) -> String {
    req.summary
        .split('`')
        .nth(1)
        .map_or_else(|| req.pattern.clone(), str::to_owned)
}

/// The question text, built by code from the rule and the parsed command (VM-70). The model writes none of it.
fn question_text(req: &AskRequest, ask: Ask, rule: &str, command: &str) -> String {
    match ask {
        Ask::Destructive(class) => destructive_text(class, rule, command),
        Ask::SecretThirdTry => secret_text(),
        // Thinking and bust questions are not asked through the approver; an approval text is the safe fallback.
        Ask::Approval { session } => approval_text(&req.summary, session),
        Ask::Thinking | Ask::Bust => approval_text(&req.summary, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_approval_picks_allow() {
        // "keep the level" and "not yet" are thinking and cache-bust picks: they never allow a tool call (VM-81)
        assert_eq!(answer_of(Outcome::Allow(Pick::Once)), Answer::AllowOnce);
        assert_eq!(answer_of(Outcome::Allow(Pick::Session)), Answer::AllowSession);
        for pick in [
            Pick::KeepLevel,
            Pick::NotYet,
            Pick::SwitchNow,
            Pick::CompactThenSwitch,
            Pick::GoAhead,
            Pick::CompactFirst,
        ] {
            assert_eq!(answer_of(Outcome::Allow(pick)), Answer::Deny, "{pick:?}");
        }
    }
}
