//! The turn state: events from the helper, the TUI and the agent, and the invariants of the agent path
//! (design 4.3, 7; VM-06, VM-30, VM-31, VM-39, VM-40, VM-57, VM-102, VM-106).
//!
//! The audio of one session is one FIFO: acknowledgements and sentences. A stop drops the FIFO and the playing item,
//! and makes a new generation current, so late sentences of the old one are discarded (F15).

use std::collections::{BTreeSet, VecDeque};

use crate::ack::{self, AckLedger};

/// The events the state machine takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Voice mode turns on: the contract notice is sent (VM-06).
    VoiceOn,
    /// Voice mode turns off: stop and drop, the run continues (the helper release is P2/P5).
    VoiceOff,
    /// The user starts to speak.
    UtteranceStart,
    /// The end-of-utterance decision for utterance `id` with its text: an acknowledgement, then a prompt, or a steer
    /// while a run is active (VM-106).
    UtteranceEnd {
        /// The utterance's sequence number.
        id: u64,
        /// The recognised text.
        text: String,
    },
    /// The acknowledgement of utterance `id` has played.
    AckDone {
        /// The utterance whose acknowledgement played.
        id: u64,
    },
    /// A sentence of generation `generation` is synthesised.
    TtsReady {
        /// The generation the sentence belongs to.
        generation: u64,
        /// The sentence's text.
        sentence: String,
    },
    /// The synthesis of a sentence failed (F12: speech off, text continues).
    TtsFailed,
    /// The playing sentence has ended.
    AudioDone,
    /// "Stop": speech stops and the queue is dropped; a run is never aborted by it (VM-57).
    Stop,
    /// A barge-in is confirmed: speech stops as for `Stop`, and the run goes on; the user's audio is the next utterance
    /// (VM-52, VM-57).
    BargeIn,
    /// A tool call starts.
    ToolStart,
    /// A tool call ends: steers queued during the run are delivered here (VM-106).
    ToolEnd,
    /// The agent's answer text arrives as an assistant entry; the run ends.
    AgentAnswer {
        /// The answer's text.
        text: String,
    },
    /// The session is resumed (restart): the contract notice is re-sent with voice on (VM-102).
    Resume,
}

/// What reaches the session: an agent answer is stored as an assistant entry; an acknowledgement is refused (VM-31).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    Answer,
    Ack,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Item {
    Ack(u64),
    Sentence(u64, String),
}

/// The turn state machine.
#[derive(Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per state of the session; each is checked by a test"
)]
pub struct Turn {
    voice_on: bool,
    speech_ok: bool,
    generation: u64,
    run_active: bool,
    in_tool: bool,
    ledger: AckLedger,
    audio: VecDeque<Item>,
    playing: Option<Item>,
    ack_started: Vec<u64>,
    started: Vec<(u64, String)>,
    steer_queue: Vec<String>,
    delivered: Vec<String>,
    assistant_entries: u64,
    acks_to_session: u64,
    session: Vec<Origin>,
    notices: u64,
    contract_in_context: bool,
    late_discarded: u64,
    stale_started: u64,
    timers: Vec<u64>,
}

impl Turn {
    /// A session with voice off and no run.
    #[must_use]
    pub fn new() -> Self {
        Self {
            speech_ok: true,
            ..Self::default()
        }
    }

    /// Applies one event.
    pub fn apply(&mut self, event: Event) {
        match event {
            Event::VoiceOn => {
                if !self.voice_on {
                    self.voice_on = true;
                    self.contract_in_context = true;
                    self.notices += 1;
                }
            }
            Event::VoiceOff => {
                if self.voice_on {
                    self.voice_on = false;
                    self.notices += 1;
                }
                self.stop_speech();
                self.release_idle_state();
            }
            Event::UtteranceStart => {}
            Event::UtteranceEnd { id, text } => self.utterance_end(id, text),
            Event::AckDone { id } => {
                if self.playing == Some(Item::Ack(id)) {
                    self.playing = None;
                    self.reach_session(Origin::Ack);
                }
                self.pump();
            }
            Event::TtsReady { generation, sentence } => {
                if self.voice_on && self.speech_ok && generation == self.generation {
                    self.audio.push_back(Item::Sentence(generation, sentence));
                    self.pump();
                } else {
                    self.late_discarded += 1;
                }
            }
            Event::TtsFailed => {
                self.speech_ok = false;
                self.stop_speech();
            }
            Event::AudioDone => {
                if matches!(self.playing, Some(Item::Sentence(..))) {
                    self.playing = None;
                }
                self.pump();
            }
            Event::Stop | Event::BargeIn => self.stop_speech(),
            Event::ToolStart => self.in_tool = true,
            Event::ToolEnd => {
                self.in_tool = false;
                self.delivered.append(&mut self.steer_queue);
            }
            Event::AgentAnswer { text: _ } => {
                self.reach_session(Origin::Answer);
                self.run_active = false;
                self.in_tool = false;
            }
            Event::Resume => {
                self.contract_in_context = false;
                if self.voice_on {
                    self.contract_in_context = true;
                    self.notices += 1;
                }
            }
        }
    }

    /// The end of an utterance: its acknowledgement is queued once; the text is a steer while a run is active, else it
    /// starts the run (a prompt).
    fn utterance_end(&mut self, id: u64, text: String) {
        if !self.voice_on {
            return;
        }
        // The turn timer of the previous utterance is cancelled: one timer is held at most (VM-190).
        self.timers.clear();
        self.timers.push(id);
        if self.ledger.take(id) {
            self.audio.push_back(Item::Ack(id));
        }
        if self.run_active {
            self.steer_queue.push(text);
        } else {
            self.run_active = true;
        }
        self.pump();
    }

    /// Starts a run (a prompt was sent to the agent).
    pub fn start_run(&mut self) {
        self.run_active = true;
    }

    /// Whether a run is active.
    #[must_use]
    pub fn run_active(&self) -> bool {
        self.run_active
    }

    /// The generation that is current.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The acknowledgements that started playing, in order.
    #[must_use]
    pub fn acks_played(&self) -> Vec<u64> {
        self.ack_started.clone()
    }

    /// Sentences started on the audio output, with their generation (the audio that played).
    #[must_use]
    pub fn started(&self) -> &[(u64, String)] {
        &self.started
    }

    /// Steers delivered at tool boundaries, in order.
    #[must_use]
    pub fn delivered(&self) -> &[String] {
        &self.delivered
    }

    /// Assistant entries written (from answers only).
    #[must_use]
    pub fn assistant_entries(&self) -> u64 {
        self.assistant_entries
    }

    /// Acknowledgements stored by the session as entries (must stay 0, VM-31): counted from what the session stored.
    #[must_use]
    pub fn ack_entries(&self) -> u64 {
        u64::try_from(self.session.iter().filter(|o| **o == Origin::Ack).count()).unwrap_or(u64::MAX)
    }

    /// Acknowledgements that reached the session path (VM-31): each is counted, and none is stored.
    #[must_use]
    pub fn acks_to_session(&self) -> u64 {
        self.acks_to_session
    }

    /// Hidden notices sent for the voice contract or the off line (VM-06).
    #[must_use]
    pub fn notices(&self) -> u64 {
        self.notices
    }

    /// Late sentences (of a stopped generation) that were seen and discarded (F15).
    #[must_use]
    pub fn late_discarded(&self) -> u64 {
        self.late_discarded
    }

    /// Whether speech is on for the session.
    #[must_use]
    pub fn speech_ok(&self) -> bool {
        self.speech_ok
    }

    /// Turn timers armed and not yet cancelled: the timer of the last utterance while voice is on (VM-190).
    #[must_use]
    pub fn timer_count(&self) -> usize {
        self.timers.len()
    }

    /// Sentence audio held live: the sentence playing and the sentences queued behind it (VM-195).
    #[must_use]
    pub fn tts_cache_len(&self) -> usize {
        self.audio
            .iter()
            .filter(|item| matches!(item, Item::Sentence(..)))
            .count()
            + usize::from(matches!(self.playing, Some(Item::Sentence(..))))
    }

    /// Acknowledgement audio held live: the acknowledgement playing and the ones queued behind it (VM-195).
    #[must_use]
    pub fn ack_cache_len(&self) -> usize {
        self.audio.iter().filter(|item| matches!(item, Item::Ack(_))).count()
            + usize::from(matches!(self.playing, Some(Item::Ack(_))))
    }

    /// Transcript text held in memory: steers queued and delivered (VM-195).
    #[must_use]
    pub fn transcript_len(&self) -> usize {
        self.steer_queue.len() + self.delivered.len()
    }

    /// Checks the invariants; the error names the first one broken.
    ///
    /// # Errors
    /// The name of the broken invariant.
    pub fn check(&self) -> Result<(), String> {
        if self.stale_started > 0 {
            return Err("a sentence of a stopped generation started".into());
        }
        if self.ack_entries() > 0 {
            return Err("an acknowledgement was stored as an assistant entry".into());
        }
        let unique: BTreeSet<u64> = self.ack_started.iter().copied().collect();
        if unique.len() != self.ack_started.len() {
            return Err("an acknowledgement played twice for one utterance".into());
        }
        if !self.voice_on && (self.playing.is_some() || !self.audio.is_empty()) {
            return Err("audio is queued with voice off".into());
        }
        Ok(())
    }

    /// An item that reached the session: an answer is stored; an acknowledgement is counted and refused (VM-31).
    fn reach_session(&mut self, origin: Origin) {
        match origin {
            Origin::Answer => {
                self.assistant_entries += 1;
                self.session.push(origin);
            }
            Origin::Ack => self.acks_to_session += 1,
        }
    }

    /// Stop: the playing item and the queue are dropped, and the generation is new (VM-39, VM-40).
    fn stop_speech(&mut self) {
        self.playing = None;
        self.audio.clear();
        self.generation += 1;
    }

    /// Voice off drops what the idle session holds: the speech cache, the acknowledgement cache, the transcript buffers
    /// and the turn timers (VM-190, VM-195). The acknowledgement ledger stays: one acknowledgement per utterance.
    fn release_idle_state(&mut self) {
        self.started.clear();
        self.ack_started.clear();
        self.steer_queue.clear();
        self.delivered.clear();
        self.timers.clear();
    }

    /// Starts the next item when nothing plays.
    fn pump(&mut self) {
        if self.playing.is_some() {
            return;
        }
        let Some(item) = self.audio.pop_front() else {
            return;
        };
        match &item {
            Item::Ack(id) => self.ack_started.push(*id),
            Item::Sentence(generation, sentence) => {
                if *generation != self.generation {
                    self.stale_started += 1;
                }
                self.started.push((*generation, sentence.clone()));
            }
        }
        self.playing = Some(item);
    }
}

/// The phrase an acknowledgement plays for utterance `id` (VM-30): chosen by code, never sent to the agent.
#[must_use]
pub fn ack_phrase(id: u64) -> &'static str {
    ack::choose(id)
}
