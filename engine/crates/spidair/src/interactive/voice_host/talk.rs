//! What voice mode says and when (operator, 2026-12-22): which messages are answered aloud, the reply turned into speech,
//! the engine's own short words while the agent works, the half sentences held for their rest, and the reply's own words
//! heard back through the speakers. Pure: events and a clock in, [`Act`]s out; [`super`] carries them out.

use ext_voice::{Control, PhraseRegistry, Route, RunState, SPEED_MAX, SPEED_MIN, route};
use spidair_tui::app::view_names::VIEW_NAMES;
use std::time::{Duration, Instant};

use spidair_tui::voice::strip::SpeechEvent;
use spidair_types::{VOICE_TAG, is_spoken};
use spidair_voice::ack::{
    FAILED_PHRASE, HELD_UP_PHRASE, PROGRESS_PHRASES, SLOW_ANSWER_MS, SLOW_PHRASES, TOOL_PHRASES, WAITING_PHRASE, rotate,
};
use spidair_voice::answer::ReplyParser;
use spidair_voice::echo::{share, words};
use spidair_voice::transcript::{Finish, drop_reason, finish_of, join};

/// How long an unfinished sentence waits for the user to go on, after the silence that ended it.
const HOLD: Duration = Duration::from_secs(4);
/// The shortest transcript the echo rule drops: a short answer may repeat the question's words.
const ECHO_MIN_WORDS: usize = 5;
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
const ECHO_STRIKES: u32 = 2;
/// The longest wait between two progress words, as a multiple of `voice.spokenProgressSec`.
const PROGRESS_BACKOFF: u32 = 8;
/// The typed prompts remembered until the conversation shows them.
const TYPED_KEPT: usize = 16;
/// The voiced audio under which the helper sends no utterance to recognition (VM-12): an interruption that short was noise.
const NO_WORDS_MS: u64 = 500;
/// The tool that waits for the user on screen.
const ASK_TOOL: &str = "ask_user_question";

/// What the host is asked to do.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Act {
    /// Synthesise and play `text` as `generation`.
    Speak { generation: u64, text: String },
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

/// A sentence sent to speech and not yet played out.
#[derive(Debug)]
struct Sentence {
    generation: u64,
    words: usize,
    text: String,
    sent: Instant,
    /// The engine's own words (an acknowledgement), not the reply's.
    filler: bool,
}

/// The reply being spoken from one assistant message.
#[derive(Debug, Default)]
struct Reply {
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
    /// Quiet because he spoke over the reply: undone when what he "said" turns out to be noise.
    barged: bool,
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
            barged: false,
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
    start: Instant,
    end: Option<Instant>,
}

/// The settings the talking follows.
#[derive(Debug, Clone, Copy)]
pub(super) struct Manners {
    /// `voice.acknowledge`: the engine says it is working.
    pub(super) acknowledge: bool,
    /// `voice.spokenProgressSec`.
    pub(super) progress_every: Duration,
}

/// The conversation as voice mode follows it.
#[derive(Debug)]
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
    pending: Vec<Sentence>,
    played: Vec<Played>,
    /// The echo canceller is on, so the mic may hear the reply.
    cancelling: bool,
    echoes: u32,
    next_generation: u64,
    fillers: u64,
    /// The tool that runs and when it started, for "what are you doing".
    tool: Option<(String, Instant)>,
    /// The interval of the progress words: `voice.spokenProgressSec`, or what was asked by voice; none after "work
    /// quietly".
    every: Option<Duration>,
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
            played: Vec::new(),
            cancelling: false,
            echoes: 0,
            next_generation: 1,
            fillers: 0,
            tool: None,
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
        for sentence in self.pending.drain(..) {
            out.push(Act::Stop {
                generation: sentence.generation,
            });
        }
        self.reply = None;
    }

    /// A sentence the voice mode says about itself.
    pub(super) fn say_line(&mut self, line: String, now: Instant, out: &mut Vec<Act>) {
        self.queue(line, true, now, out);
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

    /// The echo canceller was switched on or off by the helper.
    pub(super) fn canceller(&mut self, on: bool) {
        self.cancelling = on;
        if on {
            self.echoes = 0;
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
        self.reply = (self.spoken_turn && !quiet).then(Reply::default);
    }

    pub(super) fn reply_delta(&mut self, delta: &str, now: Instant, out: &mut Vec<Act>) {
        let Some(reply) = self.reply.as_mut() else { return };
        reply.streamed = true;
        let ready = reply.parser.push(delta);
        if let Some(turn) = self.turn.as_mut()
            && !turn.shown
            && !delta.trim().is_empty()
        {
            turn.text_at.get_or_insert(now);
        }
        self.say(ready, now, out);
    }

    pub(super) fn reply_end(&mut self, whole: &str, now: Instant, out: &mut Vec<Act>) {
        let Some(mut reply) = self.reply.take() else { return };
        let mut ready = Vec::new();
        if !reply.streamed {
            ready.extend(reply.parser.push(whole));
        }
        ready.extend(reply.parser.finish());
        self.say(ready, now, out);
    }

    /// A tool starts: the user hears that the agent is on it, when nothing was said yet; a question on screen is named.
    pub(super) fn tool_start(&mut self, tool: &str, now: Instant, out: &mut Vec<Act>) {
        self.tool = Some((tool.to_owned(), now));
        let Some(turn) = self.turn.as_ref() else { return };
        if !self.spoken_turn || turn.quiet || self.talking {
            return;
        }
        if tool == ASK_TOOL {
            self.filler(WAITING_PHRASE, now, out);
        } else if !turn.spoke {
            let phrase = rotate(&TOOL_PHRASES, self.fillers);
            self.filler(phrase, now, out);
        }
    }

    /// The run waits to send its request again: said once, and no progress words until it goes on.
    pub(super) fn held_up(&mut self, waiting: bool, now: Instant, out: &mut Vec<Act>) {
        let Some(turn) = self.turn.as_mut() else { return };
        let news = waiting && !turn.held_up && !turn.quiet && self.spoken_turn;
        turn.held_up = waiting;
        turn.last_sound = now;
        if news {
            self.filler(HELD_UP_PHRASE, now, out);
        }
    }

    /// The run ended; `failed` when its last answer is an error.
    pub(super) fn agent_end(&mut self, failed: bool, now: Instant, out: &mut Vec<Act>) {
        if let Some(turn) = self.turn.as_mut() {
            turn.running = false;
            self.tool = None;
            if failed && self.spoken_turn && !turn.quiet {
                self.filler(FAILED_PHRASE, now, out);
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
        if voiced_ms < NO_WORDS_MS {
            self.not_words(out);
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
    pub(super) fn heard(&mut self, text: &str, voiced_ms: u64, now: Instant, out: &mut Vec<Act>) {
        let text = one_line(text);
        let text = text.as_str();
        if let Some(reason) = drop_reason(text, voiced_ms) {
            self.not_words(out);
            out.push(Act::Log(format!("dropped final: {reason}")));
            return;
        }
        if self.is_echo(text, now) {
            self.not_words(out);
            self.echoes += 1;
            out.push(Act::Show(SpeechEvent::Notice(ECHO_DROPPED.to_owned())));
            out.push(Act::Log("dropped final: the reply's own words, heard back".to_owned()));
            if self.echoes == ECHO_STRIKES {
                self.cancelling = false;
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
                out.push(Act::Show(SpeechEvent::Heard(text)));
                out.push(Act::Command(control));
                return;
            }
            // Only the name of a view is a navigation: "show me the diff" is for the agent.
            Route::Navigate(name) if VIEW_NAMES.iter().any(|(view, _)| view.eq_ignore_ascii_case(&name)) => {
                out.push(Act::Show(SpeechEvent::Heard(text)));
                out.push(Act::Open(name));
                return;
            }
            _ => {}
        }
        // He has moved on: what is still to be said of the reply before is not said after his new words.
        for sentence in self.pending.drain(..) {
            out.push(Act::Stop {
                generation: sentence.generation,
            });
        }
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
        if !self.manners.acknowledge || !self.spoken_turn || !self.pending.is_empty() {
            return;
        }
        let Some(turn) = self.turn.as_mut() else { return };
        if !turn.running || turn.quiet || turn.held_up {
            return;
        }
        // "work quietly": no words of the voice mode's own, the answer is still read.
        let Some(every) = self.every else { return };
        if turn.spoke {
            let wait = every * (1 << turn.progress.min(3)).min(PROGRESS_BACKOFF);
            if now.saturating_duration_since(turn.last_sound) >= wait {
                let phrase = rotate(&PROGRESS_PHRASES, u64::from(turn.progress));
                turn.progress += 1;
                self.filler(phrase, now, out);
            }
        } else if now.saturating_duration_since(turn.started) >= Duration::from_millis(SLOW_ANSWER_MS) {
            let phrase = rotate(&SLOW_PHRASES, self.fillers);
            self.filler(phrase, now, out);
        }
    }

    /// The engine's own words, outside the reply.
    fn filler(&mut self, phrase: &str, now: Instant, out: &mut Vec<Act>) {
        if !self.manners.acknowledge {
            return;
        }
        self.fillers += 1;
        self.queue(phrase.to_owned(), true, now, out);
    }

    /// The reply's next sentences.
    fn say(&mut self, sentences: Vec<String>, now: Instant, out: &mut Vec<Act>) {
        if self.turn.as_ref().is_some_and(|t| t.quiet) {
            return;
        }
        for sentence in sentences {
            // The previous reply stays on the panel until this one has something to say.
            if let Some(turn) = self.turn.as_mut()
                && !turn.shown
            {
                turn.shown = true;
                out.push(Act::Show(SpeechEvent::NewAnswer));
            }
            out.push(Act::Show(SpeechEvent::Produced(sentence.clone())));
            self.queue(sentence, false, now, out);
        }
    }

    fn queue(&mut self, text: String, filler: bool, now: Instant, out: &mut Vec<Act>) {
        let generation = self.next_generation;
        self.next_generation += 1;
        if let Some(turn) = self.turn.as_mut() {
            turn.spoke = true;
            turn.last_sound = now;
        }
        out.push(Act::Log(format!(
            "tts request: sentence {generation}, {} chars{}",
            text.chars().count(),
            if filler { " (acknowledgement)" } else { "" }
        )));
        self.pending.push(Sentence {
            generation,
            words: text.split_whitespace().count(),
            text: text.clone(),
            sent: now,
            filler,
        });
        out.push(Act::Speak { generation, text });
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
        let Some(sentence) = self.pending.iter().find(|s| s.generation == generation) else {
            return;
        };
        out.push(Act::Log(format!(
            "tts first audio {} ms after the sentence was sent",
            now.saturating_duration_since(sentence.sent).as_millis()
        )));
        if audio_ms.is_some() {
            self.played.push(Played {
                words: words(&sentence.text),
                start: now,
                end: None,
            });
        }
        if sentence.filler {
            out.push(Act::Show(SpeechEvent::Filler(sentence.text.clone())));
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
                words: sentence.words,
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
        if reason == "done" && !sentence.filler {
            out.extend((0..sentence.words).map(|_| Act::Show(SpeechEvent::WordSpoken)));
        }
        if self.pending.is_empty() {
            out.push(Act::Show(SpeechEvent::SpeechDone));
            if self.turn.as_ref().is_some_and(|t| t.running) {
                out.push(Act::Show(SpeechEvent::Thinking));
            }
        }
    }

    /// The user spoke over the reply: the speech stops at once, as for the stop control, until it is known what he said.
    pub(super) fn barge(&mut self, now: Instant, out: &mut Vec<Act>) {
        self.stop_speech(now, out);
        if let Some(turn) = self.turn.as_mut() {
            turn.barged = true;
        }
    }

    /// What was heard was no words (a cough, the reply heard back): it leaves the panel, and what the agent says next is
    /// spoken again when it had interrupted.
    pub(super) fn not_words(&mut self, out: &mut Vec<Act>) {
        out.push(Act::Show(SpeechEvent::NotWords));
        if let Some(turn) = self.turn.as_mut()
            && turn.barged
        {
            turn.barged = false;
            turn.quiet = false;
        }
    }

    /// Stops the speech: every sentence still queued is dropped, and nothing more is said of this turn.
    pub(super) fn stop_speech(&mut self, now: Instant, out: &mut Vec<Act>) {
        for sentence in self.pending.drain(..) {
            out.push(Act::Stop {
                generation: sentence.generation,
            });
        }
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
        self.played.retain(|p| p.end.is_none_or(|end| end >= began));
        let heard = words(text);
        if !self.cancelling || heard.len() < ECHO_MIN_WORDS {
            return false;
        }
        let spoken: Vec<String> = self
            .played
            .iter()
            .filter(|p| p.start <= now)
            .flat_map(|p| p.words.iter().cloned())
            .collect();
        let answers = heard
            .first()
            .is_some_and(|word| ANSWERS.contains(&word.as_str()) && !spoken.contains(word));
        !answers && share(text, &spoken) >= ECHO_SHARE
    }
}

/// A transcript on one line: a recogniser puts each of its segments on a line of its own.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The user message of an utterance: tagged, with the voice note in front when the context does not hold it yet.
pub(super) fn voice_prompt(noted: bool, text: &str) -> String {
    if noted {
        format!("{VOICE_TAG} {text}")
    } else {
        format!("{}\n\n{VOICE_TAG} {text}", spidair_types::VOICE_NOTE)
    }
}

#[cfg(test)]
mod tests;
