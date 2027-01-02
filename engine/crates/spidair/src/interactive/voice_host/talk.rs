//! What voice mode says and when (operator, 2026-12-22): which messages are answered aloud, the reply turned into speech,
//! the engine's own short words while the agent works, the half sentences held for their rest, and the reply's own words
//! heard back through the speakers. Pure: events and a clock in, [`Act`]s out; [`super`] carries them out.

use ext_voice::{Control, PhraseRegistry, Route, RunState, SPEED_MAX, SPEED_MIN, route};
use spidair_tui::app::view_names::VIEW_NAMES;
use std::collections::{BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use spidair_tui::voice::strip::SpeechEvent;
use spidair_types::{VOICE_TAG, is_spoken};
use spidair_voice::ack::{
    FAILED_PHRASE, HELD_UP_PHRASE, PROGRESS_PHRASES, SLOW_ANSWER_MS, SLOW_PHRASES, TOOL_PHRASES, WAITING_PHRASE, rotate,
};
use spidair_voice::answer::{REST_ON_SCREEN, ReplyParser};
use spidair_voice::echo::{share, words};
use spidair_voice::transcript::{Finish, Over, drop_reason, finish_of, join, over};
use spidair_voice::tts::{FINISH_SECONDS, LONGEST_SECONDS, Pace};

/// How long an unfinished sentence waits for the user to go on, after the silence that ended it.
const HOLD: Duration = Duration::from_secs(4);
/// From this many words on, a transcript is held against whole sentences of the reply. A shorter one may be the user's own
/// use of the same words, so only what played just before it counts (see [`Talk::is_piece`]).
const ECHO_MIN_WORDS: usize = 5;
/// Voice needed after the reply was held, in ms: the user goes on speaking, what is left of the reply does not.
const SPEAKS_ON_MS: u64 = 200;
/// How long the sound of the reply is on its way back at the most, with what the pace of its words is known by.
const ECHO_WITHIN: Duration = Duration::from_secs(2);
/// The start of an utterance is told this much after it, and no later.
const ONSET: Duration = Duration::from_millis(400);
/// The words of an interruption are waited for this long after it ended. Then the reply goes on.
const HELD_AT_MOST: Duration = Duration::from_secs(8);
/// The share of its words found in what played that makes a transcript the echo (VM-56: 60 percent).
const ECHO_SHARE: f64 = 0.6;
/// How a user begins an answer. Said over the reply and not a word of it, it makes the utterance his, however much of the
/// question he repeats.
const ANSWERS: [&str; 14] = [
    "yes", "yeah", "yep", "no", "nope", "ok", "okay", "sure", "please", "don", "stop", "wait", "right", "correct",
];
/// The notice of an utterance dropped as the reply heard back: it may have been the user after all.
const ECHO_DROPPED: &str = "Not sent: it sounded like the reply. Say it again";
/// This many echoes heard back and the echo canceller is not trusted any more.
const ECHO_STRIKES: usize = 2;
/// Within this time. A canceller that fails lets one sentence after the other through; one that lets a rest through now
/// and then is not to cost the user his interruptions.
const STRIKES_WITHIN: Duration = Duration::from_secs(60);
/// The longest wait between two progress words, as a multiple of `voice.spokenProgressSec`.
const PROGRESS_BACKOFF: u32 = 8;
/// The typed prompts remembered until the conversation shows them.
const TYPED_KEPT: usize = 16;
/// The voiced audio under which nothing is recognised, not even a "yes". For longer ones the helper says whether words
/// will come.
const NO_WORDS_MS: u64 = 200;
/// The helper has the sentence that plays and this many more, whatever they last: no gap after a short one.
const AHEAD_SENTENCES: usize = 2;
/// The helper has this many seconds of speech, or more. The rest of a long reply waits here: a stop drops it, a new speed
/// holds for it, and its audio is not kept in memory for minutes.
const AHEAD_SECONDS: f64 = 20.0;
/// The fastest speech there is (`voice.speed`).
const SPEED_LIMIT: f64 = 2.0;
/// This many sentences of a reply in a row that could not be played, and the rest of it is not tried.
const MISSES: usize = 3;
/// The tool that waits for the user on screen.
const ASK_TOOL: &str = "ask_user_question";

/// What the host is asked to do.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Act {
    /// Synthesise and play `text` as `generation`; `ahead` of the sentences that still wait for their audio, or not at all.
    Speak { generation: u64, text: String, ahead: bool },
    /// Hold the playback where it is, or go on.
    Hold(bool),
    /// Drop `generation`.
    Stop { generation: u64 },
    /// Show on the voice panel.
    Show(SpeechEvent),
    /// Send the user's words to the agent.
    Send(String),
    /// The words were a control phrase: it is carried out here, the agent hears nothing.
    Command(Control),
    /// The words named a side view ("show files"): it is shown, the agent hears nothing.
    Open(String),
    /// Stop trusting the echo canceller.
    Distrust,
    /// A line for `spidair.log` (never the words said or heard).
    Log(String),
}

/// Something to say.
#[derive(Debug, Clone)]
struct Line {
    text: String,
    /// The reply it is of; `None` for the engine's own words (an acknowledgement).
    reply: Option<u64>,
    /// A line of the question on screen (see [`Talk::open_question`]): stopped when the question closes.
    asked: bool,
}

impl Line {
    fn own(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            reply: None,
            asked: false,
        }
    }

    fn words(&self) -> usize {
        self.text.split_whitespace().count()
    }

    fn chars(&self) -> usize {
        self.text.chars().count()
    }
}

/// A sentence sent to speech and not yet played out.
#[derive(Debug)]
struct Sentence {
    generation: u64,
    line: Line,
    sent: Instant,
    /// How long it lasts, about.
    seconds: f64,
    /// It is being heard.
    started: bool,
}

/// How much of the reply being read out was given to speech.
#[derive(Debug, Default)]
struct Reading {
    reply: u64,
    seconds: f64,
    /// The last of it was the end of a sentence.
    ended: bool,
}

impl Reading {
    /// Whether it was read out for as long as a reply is (VM-35).
    fn is_over(&self) -> bool {
        self.seconds >= LONGEST_SECONDS + if self.ended { 0.0 } else { FINISH_SECONDS }
    }
}

/// The reply being spoken from one assistant message.
#[derive(Debug, Default)]
struct Reply {
    id: u64,
    parser: ReplyParser,
    /// Its text came as deltas (a provider that sends the whole text at the end is read from the message).
    streamed: bool,
}

/// One thing the user said and the agent's work on it.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts of one turn, not a state machine"
)]
struct Turn {
    started: Instant,
    /// Between `agent_start` and `agent_end`.
    running: bool,
    /// Something was said in this turn (a reply sentence or an acknowledgement).
    spoke: bool,
    /// When something was last sent to speech or finished playing.
    last_sound: Instant,
    progress: u32,
    /// The request waits (a usage limit, a refusal): it is not work, so no progress words.
    held_up: bool,
    /// The user stopped the speech: nothing more is said.
    quiet: bool,
    /// Something of this turn was heard, or the engine said that it is on it.
    sounded: bool,
    acknowledged: bool,
    /// The reply's first sentence is on the panel (before it, the previous reply stays).
    shown: bool,
    /// When the reply's text first showed on screen, until its first sound (the `first audio` timing).
    text_at: Option<Instant>,
}

impl Turn {
    fn new(now: Instant, running: bool) -> Self {
        Self {
            started: now,
            running,
            spoke: false,
            last_sound: now,
            progress: 0,
            held_up: false,
            quiet: false,
            sounded: false,
            acknowledged: false,
            shown: false,
            text_at: None,
        }
    }
}

/// An unfinished sentence waiting for its rest.
#[derive(Debug)]
struct Held {
    text: String,
    /// When it is sent (or, for hesitations alone, dropped) if the user says no more.
    due: Instant,
}

/// What played, for the echo rule: the words of a sentence and when it played.
#[derive(Debug)]
struct Played {
    words: Vec<String>,
    /// When each word ends, in ms from the start.
    ends: Vec<u64>,
    start: Instant,
    end: Option<Instant>,
}

impl Played {
    /// The words that sounded between `from` and `to`.
    fn between(&self, from: Instant, to: Instant) -> impl Iterator<Item = &String> {
        let until = self.end.map_or(to, |end| end.min(to));
        let begins = std::iter::once(0).chain(self.ends.iter().copied());
        self.words
            .iter()
            .zip(begins.zip(&self.ends))
            .filter(move |(_, (begin, end))| {
                self.start + Duration::from_millis(*begin) <= until && self.start + Duration::from_millis(**end) >= from
            })
            .map(|(word, _)| word)
    }
}

/// `ms` of playback, `ratio` times as long.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "milliseconds of one sentence, and a ratio of two speeds"
)]
fn scaled(ms: u64, ratio: f64) -> u64 {
    (ms as f64 * ratio).round() as u64
}

/// When each word of `text` ends in `ms` of audio, by its length.
fn paced(text: &[String], ms: u64) -> Vec<u64> {
    let length = |word: &String| {
        u64::try_from(word.chars().count())
            .unwrap_or(u64::MAX)
            .saturating_add(1)
    };
    let all: u64 = text.iter().map(length).sum::<u64>().max(1);
    let mut said = 0;
    text.iter()
        .map(|word| {
            said += length(word);
            ms * said / all
        })
        .collect()
}

/// The settings the talking follows.
#[derive(Debug, Clone, Copy)]
pub(super) struct Manners {
    /// `voice.acknowledge`: the engine says it is working.
    pub(super) acknowledge: bool,
    /// `voice.spokenProgressSec`.
    pub(super) progress_every: Duration,
    /// `voice.bargeIn`: the reply waits when the user speaks over it.
    pub(super) interrupts: bool,
}

/// The voice of an utterance, as the helper measured it.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Voiced {
    pub(super) ms: u64,
    /// How much of it was there while nothing of a reply sounded, when it began over one.
    pub(super) alone_ms: Option<u64>,
    /// It was far quieter than the user is without a reply.
    pub(super) faint: bool,
}

/// The conversation as voice mode follows it.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts of the conversation (the mic, the question, the reply), not a state machine"
)]
pub(super) struct Talk {
    manners: Manners,
    /// The last user message of the conversation was spoken: its answers are read aloud.
    spoken_turn: bool,
    /// Typed prompts the conversation has not shown yet.
    typed: Vec<String>,
    reply: Option<Reply>,
    turn: Option<Turn>,
    held: Option<Held>,
    /// The user is speaking now.
    talking: bool,
    /// When the utterance being recognised began.
    heard_from: Option<Instant>,
    /// What the helper has. It is only empty when nothing waits either.
    pending: Vec<Sentence>,
    /// What is to be said after that.
    waiting: VecDeque<Line>,
    replies: u64,
    reading: Reading,
    /// The reply whose rest stays on screen.
    cut: Option<u64>,
    /// The sentences in a row that could not be played.
    misses: usize,
    pace: Pace,
    speed: f64,
    played: Vec<Played>,
    /// The mic is open while a reply plays (the echo canceller is on, or it plays on headphones), so it may hear it.
    open_mic: bool,
    /// The reply waits since then: the user spoke over it, and what he said is not known yet.
    paused: Option<Instant>,
    /// The phrases that play without a wait.
    ready: BTreeSet<String>,
    /// When the reply was heard back.
    echoes: Vec<Instant>,
    next_generation: u64,
    fillers: u64,
    /// The tool that runs and when it started, for "what are you doing".
    tool: Option<(String, Instant)>,
    /// The interval of the progress words: `voice.spokenProgressSec`, or what was asked by voice; none after "work
    /// quietly".
    every: Option<Duration>,
    /// A question is on screen: no more sentences of the reply, and no words of the engine's own, until it closes.
    question: bool,
}

impl Talk {
    pub(super) fn new(manners: Manners) -> Self {
        Self {
            every: Some(manners.progress_every),
            manners,
            spoken_turn: false,
            typed: Vec::new(),
            reply: None,
            turn: None,
            held: None,
            talking: false,
            heard_from: None,
            pending: Vec::new(),
            waiting: VecDeque::new(),
            replies: 0,
            reading: Reading::default(),
            cut: None,
            misses: 0,
            pace: Pace::default(),
            speed: 1.0,
            played: Vec::new(),
            open_mic: false,
            paused: None,
            ready: BTreeSet::new(),
            echoes: Vec::new(),
            next_generation: 1,
            fillers: 0,
            tool: None,
            question: false,
        }
    }

    /// What the control phrases see of the session (design 9.2). `running`: the agent is not idle.
    pub(super) fn run_state(&self, running: bool, speed: f64, now: Instant) -> RunState {
        // The speed in quarters, as the phrases step it.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to 3..=8 first"
        )]
        let speed_quarters = (speed * 4.0).round().clamp(f64::from(SPEED_MIN), f64::from(SPEED_MAX)) as u8;
        let seconds = |every: Duration| u32::try_from(every.as_secs()).unwrap_or(u32::MAX);
        let tool = self.tool.as_ref().filter(|_| running);
        RunState {
            speech_playing: !self.pending.is_empty(),
            run_active: running,
            question_pending: false,
            current_tool: tool.map(|(name, _)| name.clone()),
            elapsed_secs: tool.map(|(_, since)| now.saturating_duration_since(*since).as_secs()),
            speed_quarters,
            progress_secs: self.every.filter(|_| self.manners.acknowledge).map(seconds),
            progress_default_secs: seconds(self.manners.progress_every),
        }
    }

    /// The speech stops now and the rest of this answer is not read.
    pub(super) fn hush(&mut self, out: &mut Vec<Act>) {
        self.drop_pending(out);
        self.reply = None;
    }

    /// Every sentence that plays or waits is dropped, and a reply that was held is over.
    fn drop_pending(&mut self, out: &mut Vec<Act>) {
        let cut = self.is_reading() || self.paused.is_some();
        self.waiting.clear();
        for sentence in self.pending.drain(..) {
            out.push(Act::Stop {
                generation: sentence.generation,
            });
        }
        if self.paused.take().is_some() {
            out.push(Act::Hold(false));
        }
        if cut {
            out.push(Act::Show(SpeechEvent::Interrupted));
        }
    }

    /// Whether a reply is being read out.
    pub(super) fn is_reading(&self) -> bool {
        let given = self.pending.iter().map(|sentence| &sentence.line);
        given.chain(&self.waiting).any(|line| line.reply.is_some())
    }

    /// The speed is another from now on, for what plays too. The audio is stretched at playback, so nothing is made
    /// again (VM-37): only the times it takes change.
    pub(super) fn tempo(&mut self, speed: f64, now: Instant, out: &mut Vec<Act>) {
        let ratio = self.speed / speed;
        self.speed = speed;
        for sentence in &mut self.pending {
            let seconds = sentence.seconds * ratio;
            if sentence.line.reply == Some(self.reading.reply) {
                self.reading.seconds += seconds - sentence.seconds;
            }
            sentence.seconds = seconds;
        }
        // What is still to sound of the sentence that plays ends sooner, or later.
        for played in self.played.iter_mut().filter(|played| played.end.is_none()) {
            let passed = u64::try_from(now.saturating_duration_since(played.start).as_millis()).unwrap_or(u64::MAX);
            for end in played.ends.iter_mut().filter(|end| **end > passed) {
                *end = passed + scaled(*end - passed, ratio);
            }
        }
        self.hand_over(now, out);
    }

    /// The voice is another: what is not being heard yet is made again.
    pub(super) fn voice_changed(&mut self, now: Instant, out: &mut Vec<Act>) {
        self.pace = Pace::default();
        self.take_back_unheard(out);
        self.hand_over(now, out);
    }

    /// The sentences handed over and not heard yet are dropped from speech and wait again.
    fn take_back_unheard(&mut self, out: &mut Vec<Act>) {
        // The helper refuses every generation up to the last one stopped, so all of them are taken back.
        let (heard, unheard): (Vec<_>, Vec<_>) = self.pending.drain(..).partition(|sentence| sentence.started);
        self.pending = heard;
        for sentence in unheard.into_iter().rev() {
            out.push(Act::Stop {
                generation: sentence.generation,
            });
            if sentence.line.reply == Some(self.reading.reply) {
                self.reading.seconds -= sentence.seconds;
            }
            self.waiting.push_front(sentence.line);
        }
    }

    /// Gives the helper what it is to have ahead of the playback.
    fn hand_over(&mut self, now: Instant, out: &mut Vec<Act>) {
        if self.question {
            return;
        }
        while self.pending.len() <= AHEAD_SENTENCES
            || self.pending.iter().map(|sentence| sentence.seconds).sum::<f64>() < AHEAD_SECONDS
        {
            let Some(line) = self.waiting.pop_front() else { return };
            if self.is_read(&line) {
                self.queue(line, false, now, out);
                continue;
            }
            out.push(Act::Log(
                "the reply is too long to read out: the rest stays on screen".to_owned(),
            ));
            self.cut = line.reply;
            self.waiting.push_front(line);
            let cut = self.cut;
            self.leave(|line| line.reply == cut, out);
            self.queue(Line::own(REST_ON_SCREEN), false, now, out);
        }
    }

    /// Whether `line` is still said: not when its reply was read out for as long as one is. It is counted when it is.
    fn is_read(&mut self, line: &Line) -> bool {
        let Some(reply) = line.reply else { return true };
        if self.reading.reply != reply {
            self.reading = Reading {
                reply,
                ..Reading::default()
            };
        }
        if self.reading.is_over() {
            return false;
        }
        self.reading.seconds += self.pace.seconds(line.chars(), self.speed);
        self.reading.ended = line.text.ends_with(['.', '!', '?']);
        true
    }

    /// What waits and is `left` is not said: it leaves the panel, whose words are those that are read out.
    fn leave(&mut self, left: impl Fn(&Line) -> bool, out: &mut Vec<Act>) {
        let of_replies = |waiting: &VecDeque<Line>| -> Vec<Line> {
            waiting.iter().filter(|line| line.reply.is_some()).cloned().collect()
        };
        let words = of_replies(&self.waiting).iter().map(Line::words).sum();
        self.waiting.retain(|line| !left(line));
        out.push(Act::Show(SpeechEvent::Unsaid(words)));
        for line in of_replies(&self.waiting) {
            out.push(Act::Show(SpeechEvent::Produced(line.text)));
        }
    }

    /// The reply goes on where it was: nobody interrupted it.
    pub(super) fn go_on(&mut self, now: Instant, out: &mut Vec<Act>) {
        let Some(since) = self.paused.take() else { return };
        self.waited(now.saturating_duration_since(since));
        out.push(Act::Hold(false));
        out.push(Act::Show(SpeechEvent::Resumed));
    }

    /// The reply that plays stood still for `time`: its words sound that much later.
    fn waited(&mut self, time: Duration) {
        for played in self.played.iter_mut().filter(|p| p.end.is_none()) {
            played.start += time;
        }
    }

    /// What it knows of the mic and of the phrases.
    #[cfg(test)]
    pub(super) fn told(&self) -> (bool, usize) {
        (self.open_mic, self.ready.len())
    }

    /// The settings changed.
    pub(super) fn set_manners(&mut self, manners: Manners) {
        if manners.progress_every != self.manners.progress_every {
            self.every = Some(manners.progress_every);
        }
        self.manners = manners;
    }

    /// `phrase` plays without a wait from now on.
    pub(super) fn phrase_ready(&mut self, phrase: String) {
        self.ready.insert(phrase);
    }

    /// The voice or its speed changed: the phrases are rendered anew.
    pub(super) fn phrases_gone(&mut self) {
        self.ready.clear();
    }

    /// A sentence the voice mode says about itself.
    pub(super) fn say_line(&mut self, line: &str, now: Instant, out: &mut Vec<Act>) {
        self.queue(Line::own(line), false, now, out);
    }

    /// Question mode from now on: the sentence being heard ends, the ones behind it wait until [`Talk::close_question`] (so
    /// the question is read at once, not after seconds of reply in which no answer is taken), and no words of the engine's
    /// own are said.
    pub(super) fn open_question(&mut self, now: Instant, out: &mut Vec<Act>) {
        self.question = true;
        self.take_back_unheard(out);
        self.go_on(now, out);
    }

    /// A line of the question on screen. It queues behind the sentence being heard.
    pub(super) fn ask_say(&mut self, line: &str, now: Instant, out: &mut Vec<Act>) {
        let line = Line {
            text: line.to_owned(),
            reply: None,
            asked: true,
        };
        self.queue(line, false, now, out);
    }

    /// The question is over: its own lines that still wait are dropped, and the reply goes on where it was.
    pub(super) fn close_question(&mut self, now: Instant, out: &mut Vec<Act>) {
        self.question = false;
        self.pending.retain(|sentence| {
            if sentence.line.asked {
                out.push(Act::Stop {
                    generation: sentence.generation,
                });
            }
            !sentence.line.asked
        });
        // a line taken back to be made again waits: the question is decided, so it is not said any more
        self.waiting.retain(|line| !line.asked);
        self.go_on(now, out);
        self.hand_over(now, out);
    }

    /// Whether something is handed over to speech and not yet played out.
    pub(super) fn sounding(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Spoken progress every `every` seconds, or none.
    pub(super) fn set_progress(&mut self, every: Option<u32>) {
        self.every = every.map(|seconds| Duration::from_secs(u64::from(seconds)));
    }

    /// The interval of the progress words in seconds, `None` while they are off.
    #[cfg(test)]
    pub(super) fn asked_every(&self) -> Option<u64> {
        self.every.map(|every| every.as_secs())
    }

    /// The tool that ran has ended.
    pub(super) fn tool_end(&mut self) {
        self.tool = None;
    }

    /// The helper opened the mic over the replies, or closes it while one plays.
    pub(super) fn open_mic(&mut self, on: bool) {
        self.open_mic = on;
        if on {
            self.echoes.clear();
        }
    }

    /// A prompt, follow-up or steer the user typed: its answers are not read aloud.
    pub(super) fn typed(&mut self, text: &str) {
        if is_spoken(text) || text.trim().is_empty() {
            return;
        }
        if self.typed.len() == TYPED_KEPT {
            self.typed.remove(0);
        }
        self.typed.push(text.trim().to_owned());
    }

    /// A user message entered the conversation.
    pub(super) fn user_message(&mut self, text: &str, now: Instant) {
        if is_spoken(text) {
            self.spoken_turn = true;
            let turn = self.turn.get_or_insert_with(|| Turn::new(now, true));
            turn.running = true;
        } else if let Some(at) = self.typed.iter().position(|typed| text.starts_with(typed.as_str())) {
            self.typed.remove(at);
            self.spoken_turn = false;
            self.turn = None;
        }
        // Any other user message is the engine's own (a job's result): the turn goes on as it was.
    }

    pub(super) fn agent_start(&mut self, out: &mut Vec<Act>) {
        let Some(turn) = self.turn.as_mut() else { return };
        turn.running = true;
        if self.pending.is_empty() {
            out.push(Act::Show(SpeechEvent::Thinking));
        }
    }

    pub(super) fn reply_start(&mut self) {
        let quiet = self.turn.as_ref().is_some_and(|t| t.quiet);
        self.replies += 1;
        self.reply = (self.spoken_turn && !quiet).then(|| Reply {
            id: self.replies,
            ..Reply::default()
        });
    }

    pub(super) fn reply_delta(&mut self, delta: &str, now: Instant, out: &mut Vec<Act>) {
        let Some(reply) = self.reply.as_mut() else { return };
        reply.streamed = true;
        let (id, ready) = (reply.id, reply.parser.push(delta));
        if let Some(turn) = self.turn.as_mut()
            && !turn.shown
            && !delta.trim().is_empty()
        {
            turn.text_at.get_or_insert(now);
        }
        self.say(id, ready, now, out);
    }

    pub(super) fn reply_end(&mut self, whole: &str, now: Instant, out: &mut Vec<Act>) {
        let Some(mut reply) = self.reply.take() else { return };
        let mut ready = Vec::new();
        if !reply.streamed {
            ready.extend(reply.parser.push(whole));
        }
        ready.extend(reply.parser.finish());
        self.say(reply.id, ready, now, out);
    }

    /// The message broke off. The request may be sent again, and its text then comes once more as a new reply: what is
    /// left of this one is not read, nor the half sentence at its end.
    pub(super) fn reply_broke(&mut self, out: &mut Vec<Act>) {
        if let Some(reply) = self.reply.take() {
            self.leave(|line| line.reply == Some(reply.id), out);
        }
    }

    /// A tool starts: the user hears that the agent is on it, when nothing was said yet; a question on screen is named.
    pub(super) fn tool_start(&mut self, tool: &str, now: Instant, out: &mut Vec<Act>) {
        self.tool = Some((tool.to_owned(), now));
        let Some(turn) = self.turn.as_ref() else { return };
        if !self.spoken_turn || turn.quiet || self.talking {
            return;
        }
        if tool == ASK_TOOL {
            self.tell(WAITING_PHRASE, now, out);
        } else if !turn.spoke {
            self.filler(&TOOL_PHRASES, self.fillers, now, out);
        }
    }

    /// The run waits to send its request again: said once, and no progress words until it goes on.
    pub(super) fn held_up(&mut self, waiting: bool, now: Instant, out: &mut Vec<Act>) {
        let Some(turn) = self.turn.as_mut() else { return };
        let news = waiting && !turn.held_up && !turn.quiet && self.spoken_turn;
        turn.held_up = waiting;
        turn.last_sound = now;
        if news {
            self.tell(HELD_UP_PHRASE, now, out);
        }
    }

    /// The run ended; `failed` when its last answer is an error.
    pub(super) fn agent_end(&mut self, failed: bool, now: Instant, out: &mut Vec<Act>) {
        if let Some(turn) = self.turn.as_mut() {
            turn.running = false;
            self.tool = None;
            // With nothing left to be said there is nothing to wait for.
            turn.acknowledged |= self.pending.is_empty();
            if failed && self.spoken_turn && !turn.quiet {
                self.tell(FAILED_PHRASE, now, out);
            }
        }
        // With something still to be said, the end of the speech says that the turn is over.
        if self.pending.is_empty() {
            out.push(Act::Show(SpeechEvent::AgentIdle));
        }
    }

    pub(super) fn speech_start(&mut self, now: Instant) {
        self.talking = true;
        self.heard_from = Some(now);
    }

    pub(super) fn speech_end(&mut self, voiced_ms: u64, now: Instant, out: &mut Vec<Act>) {
        self.talking = false;
        if let Some(since) = self.paused {
            // The wait for his words begins now.
            self.waited(now.saturating_duration_since(since));
            self.paused = Some(now);
        }
        if voiced_ms < NO_WORDS_MS {
            self.not_words(now, out);
        }
        if let Some(held) = self.held.as_mut() {
            held.due = now + HOLD;
        }
    }

    pub(super) fn partial(&mut self, text: &str, out: &mut Vec<Act>) {
        let text = one_line(text);
        let text = match self.held.as_ref() {
            Some(held) => join(&held.text, &text),
            None => text,
        };
        out.push(Act::Show(SpeechEvent::Partial(text)));
    }

    /// An utterance's final text, with the voice it holds: its own, for a later noise may have ended before the text came.
    pub(super) fn heard(&mut self, text: &str, voice: Voiced, now: Instant, out: &mut Vec<Act>) {
        let Voiced {
            ms: voiced_ms,
            alone_ms,
            faint,
        } = voice;
        let text = one_line(text);
        let text = text.as_str();
        if let Some(reason) = drop_reason(text, voiced_ms) {
            self.not_words(now, out);
            out.push(Act::Log(format!("dropped final: {reason}")));
            return;
        }
        // It began over the reply, and nobody spoke while the reply did not sound: it was the reply, whatever the
        // recogniser made of it. An order or a short answer is over before the reply waits: that is his unless it was
        // `faint`. With barge-in off the reply never waits for the user.
        let fell_silent = self.manners.interrupts
            && alone_ms.is_some_and(|ms| ms < SPEAKS_ON_MS)
            && (faint || over(text) != Over::Command);
        if fell_silent || self.is_echo(text, now) || self.is_piece(text, now) {
            // One that began after the reply may have been his own words: it says nothing of the canceller.
            let began = self.heard_from.unwrap_or(now);
            if self.played.iter().any(|p| p.end.is_none_or(|end| end >= began)) {
                self.echoes.push(now);
            }
            self.echoes
                .retain(|at| now.saturating_duration_since(*at) < STRIKES_WITHIN);
            self.not_words(now, out);
            // A faint one was nobody: there is nothing to say again.
            if !faint {
                out.push(Act::Show(SpeechEvent::Notice(ECHO_DROPPED.to_owned())));
            }
            out.push(Act::Log("dropped final: the reply's own words, heard back".to_owned()));
            if self.echoes.len() >= ECHO_STRIKES && self.open_mic {
                self.open_mic = false;
                out.push(Act::Distrust);
            }
            return;
        }
        let text = match self.held.take() {
            Some(held) => join(&held.text, text),
            None => text.to_owned(),
        };
        match finish_of(&text) {
            Finish::Complete => self.send(text, now, out),
            unfinished => {
                // He interrupted, and has not said all of it: the reply does not go on meanwhile.
                if self.paused.is_some() {
                    self.stop_speech(now, out);
                }
                out.push(Act::Log(format!(
                    "held: {} ({} chars)",
                    if unfinished == Finish::Filler {
                        "only hesitations"
                    } else {
                        "the sentence is not finished"
                    },
                    text.chars().count()
                )));
                out.push(Act::Show(SpeechEvent::Held(text.clone())));
                self.held = Some(Held { text, due: now + HOLD });
            }
        }
    }

    fn send(&mut self, text: String, now: Instant, out: &mut Vec<Act>) {
        // Commands to the voice mode itself never reach the agent (design 9.1). No extension registers a phrase yet.
        match route(&text, &PhraseRegistry::default()) {
            Route::Control(control) => {
                // "Faster" is said over the reply, to hear the rest of it.
                if !matches!(control, Control::Stop | Control::Quiet | Control::CancelThat) {
                    self.go_on(now, out);
                }
                out.push(Act::Show(SpeechEvent::Heard(text)));
                out.push(Act::Command(control));
                return;
            }
            // Only the name of a view is a navigation: "show me the diff" is for the agent.
            Route::Navigate(name) if VIEW_NAMES.iter().any(|(view, _)| view.eq_ignore_ascii_case(&name)) => {
                self.go_on(now, out);
                out.push(Act::Show(SpeechEvent::Heard(text)));
                out.push(Act::Open(name));
                return;
            }
            _ => {}
        }
        // He has moved on: what is still to be said of the reply before is not said after his new words.
        self.drop_pending(out);
        self.reply = None;
        self.ended(now);
        out.push(Act::Show(SpeechEvent::Heard(text.clone())));
        self.turn = Some(Turn::new(now, false));
        out.push(Act::Send(text));
        out.push(Act::Show(SpeechEvent::Thinking));
    }

    /// The clock moved: a held sentence may be due, and a silent agent may owe a word.
    pub(super) fn tick(&mut self, now: Instant, out: &mut Vec<Act>) {
        if self.talking {
            return;
        }
        if self
            .paused
            .is_some_and(|since| now.saturating_duration_since(since) >= HELD_AT_MOST)
        {
            out.push(Act::Log(
                "no words came for the interruption: the reply goes on".to_owned(),
            ));
            self.go_on(now, out);
        }
        if self.held.as_ref().is_some_and(|held| now >= held.due)
            && let Some(held) = self.held.take()
        {
            if finish_of(&held.text) == Finish::Filler {
                out.push(Act::Log("dropped held words: only hesitations".to_owned()));
                out.push(Act::Show(SpeechEvent::Dropped));
            } else {
                self.send(held.text, now, out);
            }
        }
        if !self.manners.acknowledge {
            return;
        }
        let Some(turn) = self.turn.as_mut() else { return };
        if turn.quiet || turn.held_up {
            return;
        }
        // "work quietly": no words of the voice mode's own, the answer is still read.
        let Some(every) = self.every else { return };
        // Nothing was heard since his words: also while the reply's first sentence is still being made, which takes a
        // busy speech service seconds.
        if !turn.sounded && !turn.acknowledged {
            if now.saturating_duration_since(turn.started) >= Duration::from_millis(SLOW_ANSWER_MS) {
                turn.acknowledged = true;
                self.filler(&SLOW_PHRASES, self.fillers, now, out);
            }
            return;
        }
        if !turn.running || !self.pending.is_empty() {
            return;
        }
        if turn.spoke {
            let wait = every * (1 << turn.progress.min(3)).min(PROGRESS_BACKOFF);
            if now.saturating_duration_since(turn.last_sound) >= wait {
                let progress = u64::from(turn.progress);
                turn.progress += 1;
                self.filler(&PROGRESS_PHRASES, progress, now, out);
            }
        }
    }

    /// What the user has to know: said in its turn, whatever waits before it.
    fn tell(&mut self, phrase: &str, now: Instant, out: &mut Vec<Act>) {
        if self.manners.acknowledge && !self.question {
            self.waiting.push_back(Line::own(phrase));
            self.hand_over(now, out);
        }
    }

    /// The engine's own words, outside the reply: the phrase of `set` for the `seq`-th time, or the next one after it that
    /// plays without a wait. With none ready it is only said when nothing waits before it.
    fn filler(&mut self, set: &[&'static str], seq: u64, now: Instant, out: &mut Vec<Act>) {
        if !self.manners.acknowledge || self.question {
            return;
        }
        let ready = (seq..)
            .take(set.len())
            .map(|seq| rotate(set, seq))
            .find(|phrase| self.ready.contains(*phrase));
        if ready.is_none() && !self.pending.is_empty() {
            return;
        }
        self.fillers += 1;
        let phrase = ready.unwrap_or_else(|| rotate(set, seq));
        self.queue(Line::own(phrase), ready.is_some(), now, out);
    }

    /// The reply's next sentences.
    fn say(&mut self, reply: u64, sentences: Vec<String>, now: Instant, out: &mut Vec<Act>) {
        if self.turn.as_ref().is_some_and(|t| t.quiet) {
            return;
        }
        for sentence in sentences {
            if self.cut == Some(reply) {
                return;
            }
            // The previous reply stays on the panel until this one has something to say.
            if let Some(turn) = self.turn.as_mut()
                && !turn.shown
            {
                turn.shown = true;
                out.push(Act::Show(SpeechEvent::NewAnswer));
            }
            out.push(Act::Show(SpeechEvent::Produced(sentence.clone())));
            self.waiting.push_back(Line {
                text: sentence,
                reply: Some(reply),
                asked: false,
            });
            self.hand_over(now, out);
        }
        // More than can be read out at any speed: a reply that runs away is not kept.
        if self
            .pace
            .seconds(self.waiting.iter().map(Line::chars).sum(), SPEED_LIMIT)
            > LONGEST_SECONDS * 2.0
        {
            self.reply = None;
        }
    }

    /// Gives `line` to the helper; `ahead` of the sentences that still wait for their audio.
    fn queue(&mut self, line: Line, ahead: bool, now: Instant, out: &mut Vec<Act>) {
        let filler = line.reply.is_none();
        let generation = self.next_generation;
        self.next_generation += 1;
        if let Some(turn) = self.turn.as_mut() {
            turn.spoke = true;
            turn.acknowledged |= filler;
            turn.last_sound = now;
        }
        out.push(Act::Log(format!(
            "tts request: sentence {generation}, {} chars{}",
            line.chars(),
            if filler { " (acknowledgement)" } else { "" }
        )));
        let text = line.text.clone();
        self.pending.push(Sentence {
            generation,
            seconds: self.pace.seconds(line.chars(), self.speed),
            line,
            sent: now,
            started: false,
        });
        out.push(Act::Speak {
            generation,
            text,
            ahead,
        });
    }

    /// A sentence's audio starts.
    pub(super) fn speaking(
        &mut self,
        generation: u64,
        audio_ms: Option<u64>,
        ends: Option<Vec<u64>>,
        now: Instant,
        out: &mut Vec<Act>,
    ) {
        let Some(sentence) = self.pending.iter_mut().find(|s| s.generation == generation) else {
            return;
        };
        sentence.started = true;
        if let Some(turn) = self.turn.as_mut() {
            turn.sounded = true;
        }
        out.push(Act::Log(format!(
            "tts first audio {} ms after the sentence was sent",
            now.saturating_duration_since(sentence.sent).as_millis()
        )));
        if let Some(ms) = audio_ms {
            // The helper's times are of the audio as it was made, at 1.
            self.pace.heard(sentence.line.chars(), ms, 1.0);
            let seconds = Duration::from_millis(ms).as_secs_f64() / self.speed;
            if sentence.line.reply == Some(self.reading.reply) {
                self.reading.seconds += seconds - sentence.seconds;
            }
            sentence.seconds = seconds;
            let said = words(&sentence.line.text);
            // The service's word ends are for the words as the screen counts them.
            let ends = ends.clone().filter(|ends| ends.len() == said.len());
            let ends_as_made = ends.unwrap_or_else(|| paced(&said, ms));
            self.played.push(Played {
                ends: ends_as_made.iter().map(|end| scaled(*end, 1.0 / self.speed)).collect(),
                words: said,
                start: now,
                end: None,
            });
        }
        if sentence.line.reply.is_none() {
            out.push(Act::Show(SpeechEvent::Filler(sentence.line.text.clone())));
            return;
        }
        if let Some(text_at) = self.turn.as_mut().and_then(|t| t.text_at.take()) {
            out.push(Act::Log(format!(
                "first audio {} ms after the reply showed on screen",
                now.saturating_duration_since(text_at).as_millis()
            )));
        }
        if let Some(ms) = audio_ms {
            out.push(Act::Show(SpeechEvent::SentenceStart {
                words: sentence.line.words(),
                ms,
                ends,
            }));
        }
        out.push(Act::Show(SpeechEvent::Speaking));
    }

    /// A sentence's playback ended.
    pub(super) fn played(&mut self, generation: u64, reason: &str, now: Instant, out: &mut Vec<Act>) {
        let Some(at) = self.pending.iter().position(|s| s.generation == generation) else {
            return;
        };
        let sentence = self.pending.remove(at);
        out.push(Act::Log(format!(
            "played sentence {generation}: {reason}, {} ms after it was sent",
            now.saturating_duration_since(sentence.sent).as_millis()
        )));
        self.ended(now);
        if let Some(turn) = self.turn.as_mut() {
            turn.last_sound = now;
        }
        if sentence.line.reply.is_some() {
            // Also of one that could not be played: the words after it are marked as they are said.
            out.extend((0..sentence.line.words()).map(|_| Act::Show(SpeechEvent::WordSpoken)));
            self.misses = if reason == "done" { 0 } else { self.misses + 1 };
            if self.misses == MISSES {
                out.push(Act::Log("the reply cannot be played: the rest is not tried".to_owned()));
                self.reply = None;
                self.leave(|line| line.reply.is_some(), out);
            }
        }
        self.hand_over(now, out);
        if self.pending.is_empty() {
            out.push(Act::Show(SpeechEvent::SpeechDone));
            if self.turn.as_ref().is_some_and(|t| t.running) {
                out.push(Act::Show(SpeechEvent::Thinking));
            }
        }
    }

    /// The user spoke over the reply: it waits at once, until it is known what he said. Words of his end it; a cough, or
    /// the reply heard back, does not (Agent Hub's way: a reply that was cut was lost).
    pub(super) fn barge(&mut self, now: Instant, out: &mut Vec<Act>) {
        if self.pending.is_empty() || self.paused.is_some() {
            return;
        }
        self.paused = Some(now);
        out.push(Act::Hold(true));
        out.push(Act::Show(SpeechEvent::Paused));
    }

    /// What was heard was no words (a cough, the reply heard back): it leaves the panel, and the reply it interrupted
    /// goes on.
    pub(super) fn not_words(&mut self, now: Instant, out: &mut Vec<Act>) {
        out.push(Act::Show(SpeechEvent::NotWords));
        if !self.talking {
            self.go_on(now, out);
        }
    }

    /// Stops the speech: every sentence still queued is dropped, and nothing more is said of this turn.
    pub(super) fn stop_speech(&mut self, now: Instant, out: &mut Vec<Act>) {
        self.drop_pending(out);
        self.reply = None;
        if let Some(turn) = self.turn.as_mut() {
            turn.quiet = true;
        }
        self.ended(now);
    }

    fn ended(&mut self, now: Instant) {
        for played in self.played.iter_mut().filter(|p| p.end.is_none()) {
            played.end = Some(now);
        }
    }

    /// Whether `text` is what just played, heard back: enough words, most of them in the sentences that played while
    /// the utterance was heard. One that began after the reply had ended is the user's: so many words of the reply take
    /// longer to say than its sound needs to reach the mic.
    fn is_echo(&mut self, text: &str, now: Instant) -> bool {
        let began = self.heard_from.unwrap_or(now);
        let recent = |p: &Played| p.end.is_none_or(|end| end + ECHO_WITHIN + ONSET >= began);
        self.played.retain(recent);
        let heard = words(text);
        if !self.open_mic || heard.len() < ECHO_MIN_WORDS {
            return false;
        }
        let spoken: Vec<String> = self
            .played
            .iter()
            .filter(|p| p.start <= now && p.end.is_none_or(|end| end >= began))
            .flat_map(|p| p.words.iter().cloned())
            .collect();
        let answers = heard
            .first()
            .is_some_and(|word| ANSWERS.contains(&word.as_str()) && !spoken.contains(word));
        !answers && share(text, &spoken) >= ECHO_SHARE
    }

    /// Whether `text`, one to four words, is a piece of the reply (operator, 2026-12-27: "the new version." was sent as
    /// his). Such a piece is made of what sounded in the moments before it was heard, so the same words from earlier in the
    /// reply are his own. A short answer that was not just said by the reply is always his.
    fn is_piece(&self, text: &str, now: Instant) -> bool {
        let heard = words(text);
        if heard.is_empty() || heard.len() >= ECHO_MIN_WORDS {
            return false;
        }
        let began = self.heard_from.unwrap_or(now);
        let from = began.checked_sub(ECHO_WITHIN + ONSET).unwrap_or(began);
        let sounded: Vec<&String> = self.played.iter().flat_map(|p| p.between(from, now)).collect();
        let own = heard.iter().filter(|word| !sounded.contains(word)).count();
        let over_it = self.played.iter().any(|p| p.end.is_none_or(|end| end >= began));
        let answers = heard
            .iter()
            .any(|word| ANSWERS.contains(&word.as_str()) && !sounded.contains(&word));
        // Over the reply a recogniser may get a word of it wrong. After it, only its very words are taken for it.
        let allowed = if over_it && self.open_mic {
            heard.len() * 2 / 5
        } else {
            0
        };
        !answers && own <= allowed
    }
}

/// A transcript on one line: a recogniser puts each of its segments on a line of its own.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The user message of an utterance: tagged, with `note` in front when one is due (see [`spidair_types::voice_note_due`]).
pub(super) fn voice_prompt(note: Option<&str>, text: &str) -> String {
    match note {
        None => format!("{VOICE_TAG} {text}"),
        Some(note) => format!("{note}\n\n{VOICE_TAG} {text}"),
    }
}

#[cfg(test)]
mod tests;
