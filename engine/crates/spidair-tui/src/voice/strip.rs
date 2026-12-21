//! The voice strip's reducer (VM-41, VM-45 to VM-47, VM-23, VM-97, VM-98): the state of the call, the live line and the
//! agent's text, changed only by [`SpeechEvent`]s and the clock the caller passes. It draws nothing (see [`super::render`]).

use std::time::{Duration, Instant};

use super::VoiceState;
use super::status::{remote_note_text, status_text};

/// What the voice helper and the speech clients tell the strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechEvent {
    /// Voice mode turned on (`true`) or off.
    Power(bool),
    /// The mic was muted (`true`) or unmuted.
    Muted(bool),
    /// A partial transcript while the user speaks (the live line).
    Partial(String),
    /// The final transcript: "Heard: \<words\>", before the prompt is sent.
    Heard(String),
    /// The prompt is with the agent and no speech has started.
    Thinking,
    /// A new answer's audio starts: the last answer is replaced.
    NewAnswer,
    /// Agent text that will be read aloud, appended dim.
    Produced(String),
    /// The answer's speech starts.
    Speaking,
    /// The next word is played: it fills to normal white.
    WordSpoken,
    /// The answer's speech ended.
    SpeechDone,
    /// Speech was stopped or barged in on.
    Interrupted,
    /// A failure to show on the strip (F13, F16 texts, see [`super::status`]).
    Notice(String),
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
pub struct VoiceStrip {
    /// Voice mode is on.
    on: bool,
    /// The mic is muted (VM-97); the phase below is kept under it.
    muted: bool,
    /// The phase while on and not muted: Listening, Heard, Thinking, Speaking or Interrupted.
    phase: Option<VoiceState>,
    /// The last final transcript (the "Heard" words).
    heard: String,
    /// The partial transcript while the user speaks.
    partial: Option<String>,
    /// The final transcript and when it arrived: shown for two seconds.
    final_line: Option<(String, Instant)>,
    /// A failure notice (F13, F16) for the live line, until the next utterance (or the next power on).
    notice: Option<String>,
    /// The remote-provider note, until the first utterance or the power off (VM-98).
    note: Option<String>,
    /// The note was said this session: it is said once, not once per power state (VM-98).
    note_said: bool,
    /// When voice turned on, for the elapsed time.
    started: Option<Instant>,
    /// The last answer.
    answer: Answer,
}

/// The last answer: its words, how many were spoken, and whether it was interrupted.
#[derive(Debug, Clone, Default)]
struct Answer {
    /// A new answer started (its audio may not have).
    open: bool,
    words: Vec<String>,
    spoken: usize,
    interrupted: bool,
}

/// How long the final transcript stays on the live line (design 12.1).
const FINAL_FOR: Duration = Duration::from_secs(2);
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

    /// Whether the mic is muted.
    #[must_use]
    pub fn muted(&self) -> bool {
        self.muted
    }

    /// Whether a notice is shown (the panel shows with voice off then, so the failure text is seen).
    #[must_use]
    pub fn has_notice(&self) -> bool {
        self.notice.is_some()
    }

    /// Applies one event at `now`.
    pub fn apply(&mut self, event: SpeechEvent, now: Instant) {
        match event {
            SpeechEvent::Power(true) => {
                self.on = true;
                self.phase = Some(VoiceState::Listening);
                self.started = Some(now);
                self.notice = None;
            }
            SpeechEvent::Power(false) => {
                self.on = false;
                self.phase = None;
                self.started = None;
                self.partial = None;
                self.final_line = None;
                // The remote note was said this session (VM-98): it does not come back with the next power on.
                self.note = None;
            }
            SpeechEvent::Muted(muted) => self.muted = muted,
            // An utterance is the next thing the call says: a failure notice (F13) and the note give way to it.
            SpeechEvent::Partial(text) => {
                self.notice = None;
                self.note = None;
                self.partial = Some(text);
            }
            SpeechEvent::Heard(text) => {
                self.notice = None;
                self.note = None;
                self.partial = None;
                self.phase = Some(VoiceState::Heard);
                self.final_line = Some((text.clone(), now));
                self.heard = text;
            }
            SpeechEvent::Thinking => self.phase = Some(VoiceState::Thinking),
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
            SpeechEvent::Speaking => self.phase = Some(VoiceState::Speaking),
            SpeechEvent::WordSpoken => {
                if !self.answer.interrupted && self.answer.spoken < self.answer.words.len() {
                    self.answer.spoken += 1;
                    self.phase = Some(VoiceState::Speaking);
                }
            }
            SpeechEvent::SpeechDone => {
                if self.phase == Some(VoiceState::Speaking) {
                    self.phase = Some(VoiceState::Listening);
                }
            }
            SpeechEvent::Interrupted => {
                self.phase = Some(VoiceState::Interrupted);
                if self.answer.open {
                    self.answer.interrupted = true;
                }
            }
            SpeechEvent::Notice(text) => self.notice = Some(text),
        }
    }

    /// The state the status line and the round button show.
    #[must_use]
    pub fn state(&self) -> VoiceState {
        if !self.on {
            VoiceState::Off
        } else if self.muted {
            VoiceState::Muted
        } else {
            self.phase.unwrap_or(VoiceState::Listening)
        }
    }

    /// The status line's text at `now` (VM-91). The clock is not read: the text follows the events.
    #[must_use]
    pub fn status(&self, now: Instant) -> String {
        let _ = now;
        status_text(self.state(), &self.heard, &self.first_words())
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

    /// The live line at `now`: a notice; else the partial transcript while speaking, or the final one for two seconds;
    /// else the remote note until the first utterance.
    #[must_use]
    pub fn live_line(&self, now: Instant) -> Option<String> {
        if let Some(notice) = &self.notice {
            return Some(notice.clone());
        }
        if let Some(partial) = self.partial.as_ref().filter(|_| self.on) {
            return Some(partial.clone());
        }
        if let Some((text, at)) = &self.final_line
            && now.saturating_duration_since(*at) < FINAL_FOR
        {
            return Some(text.clone());
        }
        self.note.clone()
    }

    /// The last answer's words with their shades, then the mark when it was interrupted with an unspoken rest.
    #[must_use]
    pub fn answer(&self) -> Vec<Segment> {
        let mut out: Vec<Segment> = self
            .answer
            .words
            .iter()
            .enumerate()
            .map(|(i, word)| Segment {
                text: word.clone(),
                shade: if i < self.answer.spoken {
                    Shade::Spoken
                } else {
                    Shade::Unspoken
                },
            })
            .collect();
        if self.answer.interrupted && self.answer.spoken < self.answer.words.len() {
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
        self.note = Some(text.clone());
        Some(text)
    }
}

/// The mark after an interrupted answer's unspoken rest (VM-47).
pub const INTERRUPTED: &str = "(interrupted)";
