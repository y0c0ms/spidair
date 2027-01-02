//! The voice strip's reducer (VM-41, VM-45 to VM-47, VM-23, VM-97, VM-98): the state of the call, the live line and the
//! agent's text, changed only by [`SpeechEvent`]s and the clock the caller passes. It draws nothing (see [`super::render`]).

use spidair_approve::voice::VoiceStatus;
use std::time::{Duration, Instant};

use super::VoiceState;
use super::status::{remote_note_text, status_text};

/// The user's utterance while a question is on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hearing {
    /// Speech started.
    Talking,
    /// Speech ended; its words are awaited.
    Transcribing,
}

/// What the voice helper and the speech clients tell the strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechEvent {
    /// Voice mode turned on (`true`) or off.
    Power(bool),
    /// The mic was muted (`true`) or unmuted.
    Muted(bool),
    /// The speed the host speaks at: the panel's speed control shows it (see [`super::controls::Controls::show_speed`]).
    Speed(super::Speed),
    /// A partial transcript while the user speaks (the live line).
    Partial(String),
    /// The final transcript: "Heard: \<words\>", before the prompt is sent.
    Heard(String),
    /// The prompt is with the agent and no speech has started.
    Thinking,
    /// The next reply has something to say: it replaces the last one on the panel.
    NewAnswer,
    /// The engine's own words are playing ("Checking."): the status line says them, the reply on the panel stays.
    Filler(String),
    /// An unfinished sentence is kept for its rest.
    Held(String),
    /// The kept words were dropped (hesitations alone).
    Dropped,
    /// The named output device is gone: speech waits for it.
    OutputLost(String),
    /// The output device is back.
    OutputBack,
    /// The state of the approval question asked by voice, for its dialog; `None` when the voice is done with it.
    Question(Option<VoiceStatus>),
    /// While a question is asked: the user is being heard or transcribed.
    Hearing(Option<Hearing>),
    /// What was heard was no words (noise, the reply heard back): its live words go.
    NotWords,
    /// The agent's run ended and nothing of it is still to be said.
    AgentIdle,
    /// Agent text that will be read aloud, appended dim.
    Produced(String),
    /// The last so many words that were [produced](Self::Produced) will not be read aloud: they go.
    Unsaid(usize),
    /// The answer's speech starts.
    Speaking,
    /// The next word is played: it fills to normal white.
    WordSpoken,
    /// A sentence of `words` words starts playing and lasts `ms` milliseconds: its words are marked said at the pace of
    /// the audio (by their length), until the sentence ends.
    SentenceStart {
        /// How many words the sentence has.
        words: usize,
        /// How long its audio lasts, in milliseconds.
        ms: u64,
        /// The end of each word in ms from the sentence start, when the speech service gave them.
        ends: Option<Vec<u64>>,
    },
    /// The answer's speech ended.
    SpeechDone,
    /// The user speaks over the reply: it waits.
    Paused,
    /// The reply goes on: what was heard was not the user.
    Resumed,
    /// Speech was stopped or barged in on.
    Interrupted,
    /// A failure to show on the strip (F13, F16 texts, see [`super::status`]).
    Notice(String),
    /// A failure that keeps the user from being heard, until [`Self::Recovered`].
    NotHearing(String),
    /// What failed works again: the failure's notice goes.
    Recovered,
    /// A line of information, not a failure: shown once in the text colour (until the next utterance).
    Note(String),
}

/// How a word of the answer is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shade {
    /// Spoken: normal white.
    Spoken,
    /// Produced but not (yet) spoken: dim.
    Unspoken,
    /// The "(interrupted)" mark after an unspoken rest.
    Mark,
}

/// One word of the answer (or the mark) with its shade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// The word, or the mark's text.
    pub text: String,
    /// How it is drawn.
    pub shade: Shade,
}

/// The voice strip's state. Pure: the same events and clock give the same screen.
#[derive(Debug, Clone, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts of the call, not a state machine"
)]
pub struct VoiceStrip {
    /// Voice mode is on.
    on: bool,
    /// The mic is muted (VM-97); the phase below is kept under it.
    muted: bool,
    /// The talk key is down: the mic is open whatever the mute says.
    talking: bool,
    /// Nothing the user says is heard: the mic or the transcription is down.
    deaf: bool,
    /// The phase while on and not muted: Listening, Heard, Thinking, Speaking or Interrupted.
    phase: Option<VoiceState>,
    /// The last final transcript (the "Heard" words).
    heard: String,
    /// The partial transcript while the user speaks.
    partial: Option<String>,
    /// The unfinished sentence that waits for its rest.
    held: Option<String>,
    /// The engine's own words being said.
    filler: Option<String>,
    /// The named output device that is gone.
    output_lost: Option<String>,
    /// The final transcript: shown until the next utterance or the power off (operator, 2026-12-21).
    final_line: Option<String>,
    /// A failure notice (F13, F16) for the live line, until the next utterance (or the next power on).
    notice: Option<String>,
    /// A line of information, until the first utterance or the power off.
    note: Option<String>,
    /// Who gets the user's words, for as long (VM-98). A note of its own, so no other note takes its place.
    remote: Option<String>,
    /// That note was said this session: it is said once, not once per power state (VM-98).
    note_said: bool,
    /// When voice turned on, for the elapsed time.
    started: Option<Instant>,
    /// The speed speech plays at; `None` is 1x.
    speed: Option<super::Speed>,
    /// The last answer.
    answer: Answer,
}

/// The last answer: its words, how many were spoken, and whether it was interrupted.
#[derive(Debug, Clone, Default)]
struct Answer {
    /// A new answer started (its audio may not have).
    open: bool,
    /// The user said something after this answer: it is of the turn before, and drawn so.
    old: bool,
    words: Vec<String>,
    spoken: usize,
    interrupted: bool,
    /// The sentence playing now, if the host told its length.
    pace: Option<Pace>,
    /// When it was held (see [`SpeechEvent::Paused`]).
    paused: Option<Instant>,
}

/// A sentence in playback: when it started, how long its audio is and which words it covers.
#[derive(Debug, Clone)]
struct Pace {
    /// Since when it plays at the speed in use, and how far into the audio (ms, as made at 1) it was then.
    since: Instant,
    done_ms: u64,
    ms: u64,
    from: usize,
    words: usize,
    /// The end of each word in ms from the start, when known (else the words are paced by their length).
    ends: Option<Vec<u64>>,
}

impl Pace {
    /// How far into the sentence's audio (ms, as made at 1) playback is at `now`, at `speed` hundredths.
    fn audio_at(&self, now: Instant, speed: Option<super::Speed>) -> u128 {
        let speed = speed.unwrap_or(super::Speed::NORMAL).hundredths();
        u128::from(self.done_ms) + now.saturating_duration_since(self.since).as_millis() * u128::from(speed) / 100
    }
}

/// The words of the answer the status line shows at most ("Speaking: \<first words\>").
const FIRST_WORDS: usize = 6;

impl VoiceStrip {
    /// A strip with voice off.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether voice mode is on.
    #[must_use]
    pub fn is_on(&self) -> bool {
        self.on
    }

    /// Whether the mic is muted, and not opened by the talk key.
    #[must_use]
    pub fn muted(&self) -> bool {
        self.muted && !self.talking
    }

    /// The talk key went down or up.
    pub fn set_talking(&mut self, talking: bool) {
        self.talking = talking;
    }

    /// Whether nothing the user says is heard, because the mic or the transcription is down.
    #[must_use]
    pub fn deaf(&self) -> bool {
        self.deaf
    }

    /// Whether a notice is shown (the status line shows it, with voice off too, so the failure text is seen).
    #[must_use]
    pub fn has_notice(&self) -> bool {
        self.notice.is_some()
    }

    /// Drops the notice (the next key clears a notice that turned voice off, see `App::handle_key`).
    pub fn clear_notice(&mut self) {
        self.notice = None;
    }

    /// The failure notice shown, if any (F13, F16).
    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Applies one event at `now`.
    pub fn apply(&mut self, event: SpeechEvent, now: Instant) {
        match event {
            SpeechEvent::Power(on) => self.power(on, now),
            SpeechEvent::Muted(muted) => self.muted = muted,
            // The controls' (see `App::voice_event`).
            SpeechEvent::Speed(speed) => {
                // What was heard of the sentence stays heard; its rest goes at the new speed.
                let at = self.answer.paused.unwrap_or(now);
                if let Some(pace) = self.answer.pace.as_mut() {
                    pace.done_ms = u64::try_from(pace.audio_at(at, self.speed)).unwrap_or(u64::MAX);
                    pace.since = at;
                }
                self.speed = Some(speed);
            }
            // An utterance is the next thing the call says: a failure notice (F13) and the note give way to it.
            SpeechEvent::Partial(text) => {
                self.notice = None;
                self.clear_notes();
                self.partial = Some(text);
            }
            SpeechEvent::Heard(text) => self.heard_final(text),
            SpeechEvent::Held(text) => {
                self.partial = None;
                self.held = Some(text);
                self.phase = Some(VoiceState::Listening);
            }
            SpeechEvent::Dropped => self.held = None,
            SpeechEvent::NotWords => self.partial = None,
            // The dialog's (see `App::voice_event`).
            SpeechEvent::Question(_) | SpeechEvent::Hearing(_) => {}
            SpeechEvent::AgentIdle => {
                if self.phase == Some(VoiceState::Thinking) {
                    self.phase = Some(VoiceState::Listening);
                }
            }
            SpeechEvent::Thinking => self.phase = Some(VoiceState::Thinking),
            SpeechEvent::Speaking => {
                self.filler = None;
                self.phase = Some(VoiceState::Speaking);
            }
            SpeechEvent::Filler(text) => {
                self.filler = Some(text);
                self.phase = Some(VoiceState::Speaking);
            }
            SpeechEvent::OutputLost(name) => {
                // The speech stops where it is: the highlight does not run on without it.
                self.answer.spoken = self.spoken_at(now);
                self.answer.pace = None;
                self.output_lost = Some(name);
            }
            SpeechEvent::OutputBack => self.output_lost = None,
            SpeechEvent::Notice(text) => self.notice = Some(text),
            SpeechEvent::NotHearing(text) => {
                self.notice = Some(text);
                self.deaf = true;
            }
            SpeechEvent::Recovered => {
                self.notice = None;
                self.deaf = false;
            }
            SpeechEvent::Note(text) => self.note = Some(text),
            answer => self.apply_answer(answer, now),
        }
    }

    /// Voice turns on or off.
    fn power(&mut self, on: bool, now: Instant) {
        self.on = on;
        self.phase = on.then_some(VoiceState::Listening);
        self.started = on.then_some(now);
        self.deaf = false;
        if on {
            self.notice = None;
            return;
        }
        self.partial = None;
        self.final_line = None;
        self.held = None;
        self.filler = None;
        self.output_lost = None;
        // The remote note was said this session (VM-98): it does not come back with the next power on.
        self.clear_notes();
    }

    fn clear_notes(&mut self) {
        self.note = None;
        self.remote = None;
    }

    /// The notes before the first utterance: who gets the words first.
    fn notes(&self) -> Option<String> {
        let notes: Vec<&str> = [&self.remote, &self.note]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect();
        (!notes.is_empty()).then(|| notes.join(" "))
    }

    /// An utterance's final text: the answer on the panel is of the turn before from here.
    fn heard_final(&mut self, text: String) {
        self.notice = None;
        self.clear_notes();
        self.partial = None;
        self.held = None;
        self.answer.old = true;
        self.phase = Some(VoiceState::Heard);
        self.final_line = Some(text.clone());
        self.heard = text;
    }

    /// The events of the answer's speech.
    fn apply_answer(&mut self, event: SpeechEvent, now: Instant) {
        match event {
            SpeechEvent::NewAnswer => {
                self.answer = Answer {
                    open: true,
                    ..Answer::default()
                };
            }
            SpeechEvent::Produced(text) => {
                self.answer.open = true;
                self.answer.words.extend(text.split_whitespace().map(str::to_owned));
            }
            SpeechEvent::Unsaid(words) => {
                let left = self.answer.words.len().saturating_sub(words);
                self.answer.words.truncate(left);
            }
            SpeechEvent::SentenceStart { words, ms, ends } => {
                if !self.answer.interrupted && ms > 0 {
                    self.answer.pace = Some(Pace {
                        since: now,
                        done_ms: 0,
                        ms,
                        from: self.answer.spoken,
                        words,
                        ends: ends.filter(|e| e.len() == words),
                    });
                }
            }
            SpeechEvent::WordSpoken => {
                self.answer.pace = None;
                if !self.answer.interrupted && self.answer.spoken < self.answer.words.len() {
                    self.answer.spoken += 1;
                    self.phase = Some(VoiceState::Speaking);
                }
            }
            SpeechEvent::SpeechDone => {
                self.answer.pace = None;
                self.filler = None;
                if self.phase == Some(VoiceState::Speaking) {
                    self.phase = Some(VoiceState::Listening);
                }
            }
            SpeechEvent::Paused => {
                // The highlight waits with the sound.
                self.answer.paused = self.answer.pace.is_some().then_some(now);
                self.phase = Some(VoiceState::Listening);
            }
            SpeechEvent::Resumed => {
                if let (Some(pace), Some(since)) = (self.answer.pace.as_mut(), self.answer.paused.take()) {
                    pace.since += now.saturating_duration_since(since);
                }
                self.phase = Some(VoiceState::Speaking);
            }
            SpeechEvent::Interrupted => {
                // The words said so far stay said; the rest is cut.
                self.answer.spoken = self.spoken_at(now);
                self.answer.pace = None;
                self.answer.paused = None;
                self.filler = None;
                self.phase = Some(VoiceState::Interrupted);
                if self.answer.open {
                    self.answer.interrupted = true;
                }
            }
            _ => {}
        }
    }

    /// The state the status line and the round button show.
    #[must_use]
    pub fn state(&self) -> VoiceState {
        if !self.on {
            VoiceState::Off
        } else if self.muted() {
            VoiceState::Muted
        } else {
            self.turn()
        }
    }

    /// The state of the call under a mute: a muted mic does not stop the reply being read out.
    #[must_use]
    pub fn turn(&self) -> VoiceState {
        self.phase.filter(|_| self.on).unwrap_or(VoiceState::Listening)
    }

    /// The status line's text at `now` (VM-91). The clock is not read: the text follows the events.
    #[must_use]
    pub fn status(&self, now: Instant) -> String {
        let _ = now;
        match self.state() {
            VoiceState::Speaking => {
                let words = self.filler.clone().unwrap_or_else(|| self.first_words());
                if words.is_empty() {
                    "Speaking...".to_owned()
                } else {
                    status_text(VoiceState::Speaking, &self.heard, &words)
                }
            }
            VoiceState::Listening if self.deaf => "Not listening".to_owned(),
            VoiceState::Listening if self.held.is_some() => "Go on...".to_owned(),
            state => status_text(state, &self.heard, ""),
        }
    }

    /// The named output device that is gone, if it is.
    #[must_use]
    pub fn output_lost(&self) -> Option<&str> {
        self.output_lost.as_deref()
    }

    /// The start of the answer, for "Speaking: \<first words\>".
    fn first_words(&self) -> String {
        self.answer
            .words
            .iter()
            .take(FIRST_WORDS)
            .cloned()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The live line at `now`: a notice; else the partial transcript while speaking, or the final one until the next;
    /// else the remote note until the first utterance.
    #[must_use]
    pub fn live_line(&self, now: Instant) -> Option<String> {
        let _ = now;
        if let Some(notice) = &self.notice {
            return Some(notice.clone());
        }
        if let Some(partial) = self.partial.as_ref().filter(|_| self.on) {
            return Some(partial.clone());
        }
        if let Some(held) = self.held.as_ref().filter(|_| self.on) {
            return Some(format!("{held} …"));
        }
        // The transcript stays until the next utterance, but not over the answer: once the agent is working or speaking
        // the text rows show "Working..." and the answer.
        if let Some(text) = &self.final_line
            && !matches!(self.turn(), VoiceState::Thinking | VoiceState::Speaking)
        {
            return Some(text.clone());
        }
        self.notes()
    }

    /// What the user is saying or said last, for the panel's "you" rows: the live words, the kept ones, the last
    /// final; else the note before the first utterance.
    #[must_use]
    pub fn said(&self) -> Option<String> {
        if let Some(partial) = self.partial.as_ref() {
            return Some(partial.clone());
        }
        if let Some(held) = self.held.as_ref() {
            return Some(format!("{held} …"));
        }
        self.final_line.clone().or_else(|| self.notes())
    }

    /// Whether the answer on the panel is from before the user's last words.
    #[must_use]
    pub fn answer_is_old(&self) -> bool {
        self.answer.old
    }

    /// The last final transcript (what the user said), empty before the first.
    #[must_use]
    pub fn heard_text(&self) -> &str {
        &self.heard
    }

    /// How many words are said at `now`: the ones the sentence ends marked, plus the words of the playing sentence whose
    /// share of its audio (by characters) has passed. The sentence's last word stays "being said" until its end.
    #[must_use]
    pub fn spoken_at(&self, now: Instant) -> usize {
        let a = &self.answer;
        let now = a.paused.unwrap_or(now);
        let Some(pace) = a.pace.as_ref().filter(|_| !a.interrupted) else {
            return a.spoken;
        };
        if let Some(ends) = &pace.ends {
            let elapsed = pace.audio_at(now, self.speed);
            let passed = ends
                .iter()
                .take(ends.len().saturating_sub(1))
                .filter(|e| u128::from(**e) <= elapsed)
                .count();
            return a.spoken.max(pace.from + passed);
        }
        let end = (pace.from + pace.words).min(a.words.len());
        let lens: Vec<usize> = a.words[pace.from.min(end)..end]
            .iter()
            .map(|w| w.chars().count() + 1)
            .collect();
        let total: usize = lens.iter().sum();
        if total == 0 {
            return a.spoken;
        }
        let elapsed = pace.audio_at(now, self.speed);
        let passed = elapsed.saturating_mul(total as u128) / u128::from(pace.ms.max(1));
        let (mut done, mut sum) = (0usize, 0u128);
        for len in &lens {
            sum += *len as u128;
            if sum <= passed && done + 1 < lens.len() {
                done += 1;
            } else {
                break;
            }
        }
        a.spoken.max(pace.from + done)
    }

    /// Whether a reply is being read out: a sentence of it plays, or waits for what the user says over it.
    #[must_use]
    pub fn is_reading(&self) -> bool {
        let speaking = self.phase == Some(VoiceState::Speaking) && self.filler.is_none();
        self.on && !self.answer.interrupted && (speaking || self.answer.pace.is_some())
    }

    /// Whether a sentence is playing with a known pace: the panel then wakes up often to move the highlight.
    #[must_use]
    pub fn is_pacing(&self) -> bool {
        self.answer.pace.is_some() && self.answer.paused.is_none() && !self.answer.interrupted
    }

    /// The last answer's words with their shades, then the mark when it was interrupted with an unspoken rest.
    #[must_use]
    pub fn answer(&self) -> Vec<Segment> {
        self.answer_at(None)
    }

    /// [`Self::answer`] at `now`: the playing sentence's words are shaded at the pace of its audio.
    #[must_use]
    pub fn answer_at(&self, now: Option<Instant>) -> Vec<Segment> {
        let spoken = now.map_or(self.answer.spoken, |now| self.spoken_at(now));
        let mut out: Vec<Segment> = self
            .answer
            .words
            .iter()
            .enumerate()
            .map(|(i, word)| Segment {
                text: word.clone(),
                shade: if i < spoken { Shade::Spoken } else { Shade::Unspoken },
            })
            .collect();
        if self.answer.interrupted && spoken < self.answer.words.len() {
            out.push(Segment {
                text: INTERRUPTED.to_owned(),
                shade: Shade::Mark,
            });
        }
        out
    }

    /// The time since voice turned on, at `now` (the call row's elapsed time).
    #[must_use]
    pub fn elapsed(&self, now: Instant) -> Duration {
        self.started
            .map_or(Duration::ZERO, |s| now.saturating_duration_since(s))
    }

    /// The remote-provider note, once per session (VM-98): `Some` the first time with a remote provider, then `None`,
    /// also after a power off and on. The note stays on the live line until the first utterance or the power off.
    pub fn remote_note(&mut self, provider: Option<&str>) -> Option<String> {
        if self.note_said {
            return None;
        }
        let provider = provider?;
        self.note_said = true;
        let text = remote_note_text(provider);
        self.remote = Some(text.clone());
        Some(text)
    }
}

/// The mark after an interrupted answer's unspoken rest (VM-47).
pub const INTERRUPTED: &str = "(interrupted)";
