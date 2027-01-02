//! One question put by voice (design 10.1, 10.3; F18 to F20): the text read out (built by code, VM-70), the timing of
//! listening (VM-71, VM-72), the echo of the question itself (VM-82), the re-asks (VM-78), and the question's state,
//! which decides once: the first event that decides it wins (the race tests, `tests/loom_question.rs`).

use std::collections::{BTreeSet, HashSet, VecDeque};

use crate::answer::{Ask, ClosedSet, Pick, Verdict, judge, normalise, say_line, set_for};
use crate::sync::Mutex;

/// The time the question's audio must end before listening opens, in ms (VM-71).
pub const LISTEN_DELAY_MS: u64 = 300;
/// The time a question waits for an answer once listening opens, in ms (VM-72): the screen dialog's own wait (28 Dec).
pub const ANSWER_WINDOW_MS: u64 = 60_000;
/// After the agent's own speech ends, an utterance that repeats the question's words (at least 60%) is that speech's echo
/// for this long, in ms, whenever it was captured (VM-82, F20). The echo check covers the whole window: a capture
/// after the first 500 ms is judged the same way, so a late echo of the phrase cannot allow a command. The cost: an
/// answer said within this window, which names the same words, is ignored and must be said again (never allowed).
/// The VM-56 echo matcher replaces this rule when it lands.
pub const ECHO_WINDOW_MS: u64 = 2_000;
/// Re-asks that deny a question (VM-78).
pub const RE_ASK_LIMIT: u32 = 2;
/// The time there is at least for an answer after a re-ask, in ms.
pub const RE_ASK_WINDOW_MS: u64 = 10_000;

/// The verb of a destructive rule, as the question says what it does. Each verb fits the command it is read for: the
/// words after it are its targets (or "what the command on screen names").
fn verb_for(rule: &str) -> &'static str {
    if rule.starts_with("rm.")
        || rule.starts_with("find.")
        || rule.starts_with("shred.")
        || ["git.branch", "git.stash", "git.tag", "git.update-ref"]
            .iter()
            .any(|r| rule.starts_with(r))
    {
        "Delete"
    } else if rule == "redirect.overwrite" {
        "Overwrite"
    } else if rule == "git.reset-hard" || rule.starts_with("git.clean") {
        "Reset the repository, discarding changes in"
    } else if ["git.restore", "git.checkout", "git.switch"].contains(&rule) {
        "Discard the changes in"
    } else if rule == "git.worktree" {
        "Remove"
    } else if rule == "git.reflog" {
        "Expire"
    } else if rule == "git.push-delete" {
        "Delete on the remote"
    } else if rule.starts_with("git.push") {
        "Push with force to"
    } else if rule.starts_with("git.") {
        "Run git on"
    } else if rule.starts_with("dd.") || rule.starts_with("mkfs.") {
        "Write to a device, with"
    } else {
        "Run a command on"
    }
}

/// Whether a rule names the targets of its command when it reads. A stash, a switch, a worktree and a reflog have words
/// after the subcommand that are not targets, and a redirect names its file only when it is certain (`is_plain`).
fn names_targets(rule: &str) -> bool {
    !(rule.starts_with("redirect.")
        || ["git.stash", "git.switch", "git.worktree", "git.reflog"]
            .iter()
            .any(|r| rule.starts_with(r)))
}

/// A question's read-out: the text said and shown, and the subject it names when it is denied or times out or its first
/// accept is read back ("Delete a. and b"). The subject is never cut from the text: a target may hold a full stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Readout {
    /// The text read out and shown.
    pub text: String,
    /// What the question is about, without a final full stop.
    pub subject: String,
}

/// The subject as a sentence: with its full stop, unless it has one.
fn sentence(subject: &str) -> String {
    if subject.ends_with('.') {
        subject.to_owned()
    } else {
        format!("{subject}.")
    }
}

/// The targets of a parsed command: its words after the program (and after the subcommand of `git`), up to a shell
/// operator, without flags; every word after `--` is a target, also one that starts with `-` (VM-70).
#[must_use]
pub fn targets_of(command: &str) -> Vec<String> {
    let mut words = command.split_whitespace();
    let program = words.next().unwrap_or_default();
    if program == "git" {
        words.next();
    }
    let mut operands_only = false;
    words
        .take_while(|w| !w.chars().any(|c| "&|;<>".contains(c)))
        .filter(|w| {
            if !operands_only && *w == "--" {
                operands_only = true;
                return false;
            }
            operands_only || !w.starts_with('-')
        })
        .map(str::to_owned)
        .collect()
}

/// Whether the command is one plain call of the program its rule is about, so that its words are the rule's targets. In a
/// line of several commands, behind a wrapper (`sudo`), or with quotes and expansions they may name something else.
fn is_plain(rule: &str, command: &str) -> bool {
    let program = rule.split('.').next().unwrap_or_default();
    let mut words = command.split_whitespace();
    words.next() == Some(program)
        && (program != "git" || words.next().is_some_and(|word| !word.starts_with('-')))
        && !command.trim().contains(|c: char| "&|;<>()$`\"'\\*?[{\n".contains(c))
}

/// Names up to three targets, then "and N more": "a, b and c", "a, b, c and two more".
#[must_use]
pub fn names_line(targets: &[String]) -> String {
    const WORDS: [&str; 13] = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve",
    ];
    let count_word = |n: usize| WORDS.get(n).map_or_else(|| n.to_string(), |w| (*w).to_owned());
    match targets {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, c, rest @ ..] => format!("{a}, {b}, {c} and {} more", count_word(rest.len())),
    }
}

/// The read-out of a destructive guard question, built by code from the rule and the parsed command (VM-70): what it does,
/// its targets, and that it is destructive. A target that is not certain is not named: who hears "delete build" and allows
/// it must not lose something else. The text holds no allow or deny phrase (a quick answer would be taken for the
/// question's echo, VM-82): the phrases are named only by a re-ask.
#[must_use]
pub fn destructive_text(rule: &str, command: &str) -> Readout {
    // the guard could not read the call: it says so, and does not claim to know what it does (VM-74)
    if rule == "shell.unparsed" {
        return Readout {
            text: "This command could not be read, so it may be destructive. Shall I run it?".to_owned(),
            subject: "Run the command that could not be read".to_owned(),
        };
    }
    let targets = if names_targets(rule) && is_plain(rule, command) {
        names_line(&targets_of(command))
    } else {
        String::new()
    };
    let subject = if targets.is_empty() {
        format!("{} what the command on screen names", verb_for(rule))
    } else {
        format!("{} {targets}", verb_for(rule))
    };
    Readout {
        text: format!("{} This is a destructive command. Shall I run it?", sentence(&subject)),
        subject,
    }
}

/// The line read after the first accept of a destructive question: what will happen, and that it runs on the second (VM-74).
#[must_use]
pub fn confirm_line(subject: &str) -> String {
    format!("This will happen: {} Say it once more and it runs.", sentence(subject))
}

/// The read-out of a non-destructive approval: the call's summary, then the question (no phrase is named here, VM-82).
#[must_use]
pub fn approval_text(summary: &str) -> Readout {
    Readout {
        text: format!("{summary}. Is that all right?"),
        subject: summary.to_owned(),
    }
}

/// The read-out of the secret rule's third try.
#[must_use]
pub fn secret_text() -> Readout {
    Readout {
        text: "This command reads a file that can hold secrets. Shall I run it?".to_owned(),
        subject: "This command reads a file that can hold secrets".to_owned(),
    }
}

/// The question text of the thinking-level question, with the cost in dollars (VM-81).
#[must_use]
pub fn thinking_text(cost_usd: f64) -> String {
    format!(
        "Changing the thinking level re-reads the cached prompt. That costs ${cost_usd:.2}. Say {}.",
        say_line(&set_for(Ask::Thinking))
    )
}

/// The question text of the cache-bust question, with the cost in dollars (VM-81, F18).
#[must_use]
pub fn bust_text(cost_usd: f64) -> String {
    format!(
        "This change busts the prompt cache: the next request re-reads the whole prompt, which costs ${cost_usd:.2}. Say {}.",
        say_line(&set_for(Ask::Bust))
    )
}

/// Whether an utterance is the question's own echo: at least 60% of its words are words of the question (VM-82).
#[must_use]
pub fn echoes_question(question: &str, utterance: &str) -> bool {
    let question_words: HashSet<String> = normalise(question).split(' ').map(str::to_owned).collect();
    let normal = normalise(utterance);
    let words: Vec<&str> = normal.split(' ').filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        return false;
    }
    let matched = words.iter().filter(|w| question_words.contains(**w)).count();
    matched * 5 >= words.len() * 3
}

/// The line read after a re-ask: what was heard (when it was a near miss), and the phrase to say (VM-75). In the second
/// step of a destructive question it says that the second answer is the one asked for (VM-74).
#[must_use]
pub fn reask_line(set: &ClosedSet, heard: Option<&str>, second: bool) -> String {
    let asked = second_clause(second);
    match heard {
        Some(heard) => format!("I heard {heard}.{asked} Say {}.", say_line(set)),
        None => format!("I did not get that.{asked} Say {}.", say_line(set)),
    }
}

/// The line read after a low-confidence utterance: the same as a re-ask, with the words of the second step too (VM-75).
#[must_use]
pub fn low_confidence_line(set: &ClosedSet, second: bool) -> String {
    format!(
        "I did not hear that clearly.{} Say {}.",
        second_clause(second),
        say_line(set)
    )
}

/// The sentence of a re-ask in the second step of a destructive question: the second answer is the one asked for.
fn second_clause(second: bool) -> &'static str {
    if second { " The second answer is asked for." } else { "" }
}

/// One utterance as the helper delivered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heard {
    /// The transcript.
    pub text: String,
    /// When the capture of the utterance opened, in ms on the question's clock.
    pub opened_ms: u64,
    /// The server's confidence was below the configured threshold: a re-ask, whatever the words.
    pub low_confidence: bool,
}

/// How a question ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Allowed, with what the phrase picked.
    Allow(Pick),
    /// Denied by a phrase or by two re-asks.
    Deny,
    /// No answer within the window (VM-72).
    Timeout,
}

/// What one event did to the question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The event changed nothing (not counted, not logged as an answer).
    Ignored,
    /// A re-ask: speak `line`, then the audio ends and listening opens again.
    ReAsk {
        /// The line to speak.
        line: String,
    },
    /// The first accept of a destructive question: speak `line` (what will happen). Listening opens again after it, for the
    /// second accept, which alone decides (VM-74).
    Confirm {
        /// The line to speak.
        line: String,
    },
    /// The question is decided; speak `line` (empty: nothing to say).
    Decided {
        /// The outcome.
        outcome: Outcome,
        /// The line to speak.
        line: String,
    },
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The question's audio plays: nothing is heard.
    #[default]
    Reading,
    /// Listening is open (from `listen_from` on).
    Listening,
    /// Decided: nothing changes it again.
    Decided,
}

#[derive(Debug, Default)]
struct State {
    phase: Phase,
    /// When the agent's last speech ended (the question's, or a re-ask's, or the confirm line's).
    spoke_end: u64,
    listen_from: u64,
    deadline: Option<u64>,
    re_asks: u32,
    /// The first accept of a destructive question was heard: the next accept is the second.
    confirmed: bool,
    /// The last line said after the question's text (a re-ask or the confirm line): it may be heard back, and it is not an
    /// answer.
    spoken: String,
}

/// What the question made of the last utterance, for the screen and the log: why it was taken, or why it was not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeardAs {
    /// The first accept of a destructive question.
    FirstAccept,
    /// It began before listening opened (the reply, the question or a read-back still played).
    NotListening,
    /// It repeated the words just said: taken for their echo.
    Echo,
    /// None of the answer words.
    NotAnAnswer,
    /// The server's confidence was low, or it began over the agent's speech.
    Unclear,
}

/// One question's state. The first event that decides it wins; every later event is ignored.
#[derive(Debug)]
pub struct Question {
    text: String,
    subject: String,
    set: ClosedSet,
    /// A destructive question takes two accepts (VM-74).
    two_step: bool,
    state: Mutex<State>,
}

impl Question {
    /// A question read as `text`, about `subject` (what a deny names, in words), answered from the set of `ask`. A
    /// destructive `ask` takes two accepts: the second is the one that decides it.
    #[must_use]
    pub fn new(text: &str, subject: &str, ask: Ask) -> Self {
        Self {
            text: text.to_owned(),
            subject: subject.to_owned(),
            set: set_for(ask),
            two_step: ask == Ask::Destructive,
            state: Mutex::new(State::default()),
        }
    }

    fn state(&self) -> impl std::ops::DerefMut<Target = State> + '_ {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The question's audio ended at `at_ms`: listening opens `LISTEN_DELAY_MS` later, and the answer window starts
    /// with the first listening (VM-71, VM-72). A re-ask's line ends the same way.
    pub fn audio_ended(&self, at_ms: u64) {
        let mut state = self.state();
        if state.phase == Phase::Decided {
            return;
        }
        state.phase = Phase::Listening;
        state.spoke_end = at_ms;
        let listen_from = at_ms + LISTEN_DELAY_MS;
        state.listen_from = listen_from;
        // A re-ask near the end of the window would time out as it ends.
        let deadline = state.deadline.map_or(listen_from + ANSWER_WINDOW_MS, |at| {
            at.max(listen_from + RE_ASK_WINDOW_MS)
        });
        state.deadline = Some(deadline);
    }

    /// When listening opens; `None` while the question is read.
    #[must_use]
    pub fn listen_from(&self) -> Option<u64> {
        let state = self.state();
        (state.phase != Phase::Reading).then_some(state.listen_from)
    }

    /// When the question times out; `None` before listening first opened.
    #[must_use]
    pub fn deadline(&self) -> Option<u64> {
        self.state().deadline
    }

    /// Whether a decision was made.
    #[must_use]
    pub fn is_decided(&self) -> bool {
        self.state().phase == Phase::Decided
    }

    /// Why [`Self::utterance`] ignored `heard`: it began before listening, it is no answer word, or it is the echo of the
    /// words just said. Only meaningful right after a [`Step::Ignored`], which changes nothing.
    #[must_use]
    pub fn why_ignored(&self, heard: &Heard) -> HeardAs {
        let state = self.state();
        if state.phase != Phase::Listening || heard.opened_ms < state.listen_from {
            HeardAs::NotListening
        } else if judge(&self.set, &heard.text) == Verdict::Ignored {
            HeardAs::NotAnAnswer
        } else {
            HeardAs::Echo
        }
    }

    /// One utterance, judged (VM-71, VM-72, VM-73 to VM-78, VM-82). Nothing is heard while the question is read or in the
    /// listening delay; an utterance that opened after the deadline is the timeout, not an answer; the question's own
    /// echo within the echo window after the agent's speech is ignored, but not a plain "no": it allows nothing.
    #[must_use]
    pub fn utterance(&self, heard: &Heard) -> Step {
        let mut state = self.state();
        if state.phase != Phase::Listening || heard.opened_ms < state.listen_from {
            return Step::Ignored;
        }
        if state.deadline.is_some_and(|deadline| heard.opened_ms >= deadline) {
            state.phase = Phase::Decided;
            return timeout_step(&self.subject);
        }
        let echo = heard.opened_ms < state.spoke_end + ECHO_WINDOW_MS
            && (echoes_question(&self.text, &heard.text) || echoes_question(&state.spoken, &heard.text));
        if echo && judge(&self.set, &heard.text) != Verdict::Deny {
            return Step::Ignored;
        }
        let verdict = if heard.low_confidence {
            Verdict::ReAsk { heard: None }
        } else {
            judge(&self.set, &heard.text)
        };
        match verdict {
            Verdict::Ignored => Step::Ignored,
            Verdict::Allow(_) if self.two_step && !state.confirmed => {
                // the first accept does not decide: the read-back of what will happen, then the second accept is asked for
                let line = confirm_line(&self.subject);
                state.confirmed = true;
                state.phase = Phase::Reading;
                state.spoken.clone_from(&line);
                Step::Confirm { line }
            }
            Verdict::Allow(pick) => {
                state.phase = Phase::Decided;
                Step::Decided {
                    outcome: Outcome::Allow(pick),
                    line: String::new(),
                }
            }
            Verdict::Deny => {
                state.phase = Phase::Decided;
                Step::Decided {
                    outcome: Outcome::Deny,
                    line: format!("Denied: {}", sentence(&self.subject)),
                }
            }
            Verdict::ReAsk { heard: near } => {
                state.re_asks += 1;
                if state.re_asks >= RE_ASK_LIMIT {
                    state.phase = Phase::Decided;
                    return Step::Decided {
                        outcome: Outcome::Deny,
                        line: format!("Denied: {} Two answers were not understood.", sentence(&self.subject)),
                    };
                }
                state.phase = Phase::Reading;
                let second = state.confirmed;
                let line = if heard.low_confidence {
                    low_confidence_line(&self.set, second)
                } else {
                    reask_line(&self.set, near.as_deref(), second)
                };
                state.spoken.clone_from(&line);
                Step::ReAsk { line }
            }
        }
    }

    /// The clock reached `now_ms`: a question still listening past its deadline times out (VM-72).
    #[must_use]
    pub fn tick(&self, now_ms: u64) -> Step {
        let mut state = self.state();
        match state.deadline {
            Some(deadline) if state.phase == Phase::Listening && now_ms >= deadline => {
                state.phase = Phase::Decided;
                timeout_step(&self.subject)
            }
            _ => Step::Ignored,
        }
    }
}

/// The step of a question that timed out (VM-72).
fn timeout_step(subject: &str) -> Step {
    Step::Decided {
        outcome: Outcome::Timeout,
        line: format!("Denied, no answer within 60 s: {}", sentence(subject)),
    }
}

/// A place in the line of questions of one turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket(u64);

/// The questions of one turn, in order: a question starts only when the ones before it are finished. A place given back
/// before it started (its question was dropped while it waited) is skipped.
#[derive(Debug, Default)]
pub struct Turn {
    issued: u64,
    finished: u64,
    active: Option<u64>,
    given_back: BTreeSet<u64>,
}

impl Turn {
    /// A new place at the end of the line.
    pub fn ticket(&mut self) -> Ticket {
        self.issued += 1;
        Ticket(self.issued)
    }

    /// Starts the question of `ticket` when it is first in line and nothing is active.
    pub fn try_start(&mut self, ticket: Ticket) -> bool {
        if self.active.is_none() && ticket.0 == self.finished + 1 {
            self.active = Some(ticket.0);
            true
        } else {
            false
        }
    }

    /// Ends the question of `ticket` (decided, or dropped while it was active or waiting); the next in line may start.
    pub fn finish(&mut self, ticket: Ticket) {
        if self.active == Some(ticket.0) {
            self.active = None;
            self.finished = ticket.0;
        } else if ticket.0 > self.finished {
            self.given_back.insert(ticket.0);
        }
        while self.given_back.remove(&(self.finished + 1)) {
            self.finished += 1;
        }
    }
}

// Subagent questions by voice (VM-85, VM-86, F19; design section 11.1).

/// The longest worker question read or shown (VM-85).
pub const WORKER_QUESTION_CHARS: usize = 300;
/// The words of a reply read back (VM-86).
pub const READBACK_WORDS: usize = 12;
/// The wait before a voice reply is sent (VM-86, open question 10).
pub const SEND_DELAY_MS: u64 = 3_000;

/// The line shown and read for a worker's question: `Worker asks: <question>`, cut to 300 characters (VM-85).
#[must_use]
pub fn worker_asks_line(question: &str) -> String {
    let cut: String = question.trim().chars().take(WORKER_QUESTION_CHARS).collect();
    format!("Worker asks: {cut}")
}

/// The read-back of a reply: `Sending to the worker: <first 12 words>` (VM-86).
#[must_use]
pub fn readback(reply: &str) -> String {
    let words: Vec<&str> = reply.split_whitespace().take(READBACK_WORDS).collect();
    format!("Sending to the worker: {}", words.join(" "))
}

/// What happens to a voice reply after its read-back (VM-86).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyDecision {
    /// The reply is sent when the 3 s pass.
    Send,
    /// The user said "no" or "cancel"; the reply is not sent.
    Cancelled,
}

/// Decides the reply from the word the user said within the 3 s, if any (VM-86).
#[must_use]
pub fn decide_reply(said_within_delay: Option<&str>) -> ReplyDecision {
    let word = said_within_delay.map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase());
    match word.as_deref() {
        Some("no" | "cancel") => ReplyDecision::Cancelled,
        _ => ReplyDecision::Send,
    }
}

/// One spoken item, in the order it is read (F19).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spoken {
    /// The user's spoken prompt.
    User(String),
    /// The agent's answer.
    Answer(String),
    /// A worker's question, already in its `Worker asks:` form.
    Question(String),
}

/// The queue of spoken items. A new item goes to the back, so nothing already queued is replaced (F19).
#[derive(Debug, Default)]
pub struct SpeechQueue {
    items: VecDeque<Spoken>,
}

impl SpeechQueue {
    /// Queues the user's spoken prompt.
    pub fn user_said(&mut self, text: &str) {
        self.items.push_back(Spoken::User(text.to_owned()));
    }

    /// Queues the agent's answer.
    pub fn answer(&mut self, text: &str) {
        self.items.push_back(Spoken::Answer(text.to_owned()));
    }

    /// Queues a worker's question after whatever is waiting (VM-85).
    pub fn worker_asks(&mut self, question: &str) {
        self.items.push_back(Spoken::Question(worker_asks_line(question)));
    }

    /// The next item to read, if any.
    pub fn next_item(&mut self) -> Option<Spoken> {
        self.items.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm85_worker_question_is_cut_to_300_characters() {
        let long = "q".repeat(400);
        let line = worker_asks_line(&long);
        assert!(line.starts_with("Worker asks: "));
        assert_eq!(line.chars().count(), "Worker asks: ".chars().count() + 300);
    }

    #[test]
    fn vm85_short_question_is_kept_whole() {
        assert_eq!(worker_asks_line(" Which branch? "), "Worker asks: Which branch?");
    }

    #[test]
    fn vm86_readback_names_the_first_twelve_words() {
        let reply = "one two three four five six seven eight nine ten eleven twelve thirteen";
        assert_eq!(
            readback(reply),
            "Sending to the worker: one two three four five six seven eight nine ten eleven twelve"
        );
    }

    #[test]
    fn vm86_cancel_or_no_within_the_delay_stops_the_reply() {
        assert_eq!(decide_reply(Some("Cancel.")), ReplyDecision::Cancelled);
        assert_eq!(decide_reply(Some("no")), ReplyDecision::Cancelled);
        assert_eq!(decide_reply(Some("use the other branch")), ReplyDecision::Send);
        assert_eq!(decide_reply(None), ReplyDecision::Send, "silence sends after the 3 s");
        assert_eq!(SEND_DELAY_MS, 3_000);
    }

    #[test]
    fn f19_a_question_during_the_user_utterance_is_queued_after_it_and_neither_is_lost() {
        let mut queue = SpeechQueue::default();
        queue.user_said("turn off the lights");
        queue.worker_asks("Should I delete the cache?");
        assert_eq!(queue.next_item(), Some(Spoken::User("turn off the lights".into())));
        assert_eq!(
            queue.next_item(),
            Some(Spoken::Question("Worker asks: Should I delete the cache?".into()))
        );
        assert_eq!(queue.next_item(), None);
    }

    #[test]
    fn vm85_question_is_read_after_the_current_answer() {
        let mut queue = SpeechQueue::default();
        queue.answer("The build passed.");
        queue.worker_asks("Keep the old fixture?");
        assert_eq!(queue.next_item(), Some(Spoken::Answer("The build passed.".into())));
        assert!(matches!(queue.next_item(), Some(Spoken::Question(_))));
    }
}
