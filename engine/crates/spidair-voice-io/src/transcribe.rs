//! The speech-to-text side of a session (design 5.1, 6.1; VM-12, VM-15, VM-20, VM-21, VM-22, F13). The audio of an open
//! utterance is kept in memory; a partial transcript goes out every 1.5 s while the user speaks; one final goes out per
//! utterance with at least 500 ms of voice; finals are emitted in utterance order; a refused request stops capture.
//! Requests run on their own threads and report back through the helper's message channel.

use crate::clients::{self, ClientError, Stt, stt_event};
use crate::dsp::RATE;
use crate::endpoint::{keep_transcript, sent_to_stt};
use crate::protocol::Event;
use crate::rig::Msg;
use crate::synth;
use crate::wav;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::Sender;

/// Audio kept before a start (1 s): the run of voiced frames that makes a start lies inside it.
const PRE_ROLL: usize = RATE as usize;
/// Audio kept from before the onset: 400 ms. A short first word ("Stop.", then a breath) is not five voiced frames in a
/// row, so the onset is found after it (operator, 2026-12-22: half sentences; reproduced 2026-12-24).
const LEAD_IN: u64 = RATE as u64 * 2 / 5;
/// The interval of partial transcripts while the user speaks: 1.5 s (VM-15).
const PARTIAL_EVERY: u64 = 24_000;
/// The most audio a partial sends: 20 s (VM-15).
const PARTIAL_CAP: usize = 20 * RATE as usize;
/// The vocabulary prompt: the names of the engine's commands and views (design 6.1). The user's own file is P9.
const VOCAB_PROMPT: &str = "spidair, voice, settings, compact, resume, subagents, approve, cancel that";
/// The notice when the prompt changed no word (VM-21): it names the server setting that keeps text context.
const INERT_DETAIL: &str = "the vocabulary prompt changed no word on the speech server; the server keeps text context only with -mc above 0 (--max-context)";

/// What a speech-to-text request answered, with what it needs to be shown.
#[derive(Debug)]
pub(crate) enum Done {
    /// A partial of the utterance with epoch `epoch` (the number `start` gave it, SHOULD 2).
    Partial {
        epoch: u64,
        result: Result<String, ClientError>,
    },
    /// The final of an utterance: its order `seq` and its voiced milliseconds (the stock-phrase rule, F5).
    Final {
        seq: u64,
        voiced_ms: u64,
        result: Result<String, ClientError>,
    },
    /// The startup check: the same clip with and without the vocabulary prompt (VM-21).
    Vocab {
        plain: Result<String, ClientError>,
        prompted: Result<String, ClientError>,
    },
}

/// An open utterance: its audio so far, and when its next partial is due (in the front end's sample clock).
#[derive(Debug)]
struct Open {
    pcm: Vec<i16>,
    next_partial: u64,
}

/// The speech-to-text state of one open session.
#[derive(Debug)]
pub(crate) struct Turn {
    stt: Option<Arc<Stt>>,
    tx: Sender<Msg>,
    tail: VecDeque<i16>,
    open: Option<Open>,
    partial_in_flight: bool,
    next_seq: u64,
    next_emit: u64,
    ready: BTreeMap<u64, Option<String>>,
    down: bool,
    /// The number of the utterance `start` opened last: a partial carries it, so a partial of an earlier utterance is dropped.
    epoch: u64,
}

impl Turn {
    /// The state for `stt` (None: no speech service is named, so nothing is sent).
    pub(crate) fn new(stt: Option<Arc<Stt>>, tx: Sender<Msg>) -> Self {
        Self {
            stt,
            tx,
            tail: VecDeque::with_capacity(PRE_ROLL),
            open: None,
            partial_in_flight: false,
            next_seq: 0,
            next_emit: 0,
            ready: BTreeMap::new(),
            down: false,
            epoch: 0,
        }
    }

    /// Whether capture has stopped because the speech service refused a request (F13).
    pub(crate) fn is_down(&self) -> bool {
        self.down
    }

    /// The startup check (VM-21): one known clip, sent with and without the vocabulary prompt.
    pub(crate) fn start_vocab_check(&self) {
        let Some(stt) = self.stt.clone() else {
            return;
        };
        let wav = wav::encode_mono16(&synth::vowel_train(1500, 0x5eed), RATE);
        self.spawn(move || {
            let plain = clients::transcribe_prompted(&stt, &wav, None);
            let prompted = clients::transcribe_prompted(&stt, &wav, Some(VOCAB_PROMPT));
            Msg::Stt(Done::Vocab { plain, prompted })
        });
    }

    /// One front-end frame whose first sample is at `start` (the front end's clock); `voiced` is the detector's flag.
    /// The frame joins the open utterance, the pre-roll, and a partial when one is due.
    pub(crate) fn push(&mut self, frame: &[f32], start: u64, voiced: bool) {
        let pcm: Vec<i16> = frame.iter().map(|v| to_pcm(*v)).collect();
        if let Some(open) = self.open.as_mut() {
            open.pcm.extend_from_slice(&pcm);
        }
        self.tail.extend(pcm.iter().copied());
        while self.tail.len() > PRE_ROLL {
            self.tail.pop_front();
        }
        let now = start + frame.len() as u64;
        let due = self.open.as_ref().is_some_and(|open| now >= open.next_partial);
        if due {
            if let Some(open) = self.open.as_mut() {
                open.next_partial = now + PARTIAL_EVERY;
            }
            // A partial is sent only while the user is speaking (this frame is voiced) and one is not in flight.
            if voiced && !self.partial_in_flight && !self.down {
                self.send_partial();
            }
        }
    }

    /// An utterance starts at `onset`; `now` is the end of the current frame. Its audio starts with the pre-roll.
    pub(crate) fn start(&mut self, onset: u64, now: u64) {
        self.epoch += 1;
        let samples = usize::try_from(now.saturating_sub(onset) + LEAD_IN).unwrap_or(usize::MAX);
        let take = samples.min(self.tail.len());
        let pcm: Vec<i16> = self.tail.iter().skip(self.tail.len() - take).copied().collect();
        self.open = Some(Open {
            pcm,
            next_partial: onset + PARTIAL_EVERY,
        });
    }

    /// An utterance ended with `voiced_ms` of voice: one final goes out when it has at least 500 ms (VM-12).
    pub(crate) fn end(&mut self, voiced_ms: u64) {
        let Some(open) = self.open.take() else {
            return;
        };
        if self.down || !sent_to_stt(voiced_ms) {
            return;
        }
        let Some(stt) = self.stt.clone() else {
            return;
        };
        let seq = self.next_seq;
        self.next_seq += 1;
        let wav = wav::encode_mono16(&open.pcm, RATE);
        self.spawn(move || {
            let result = clients::transcribe(&stt, &wav);
            Msg::Stt(Done::Final { seq, voiced_ms, result })
        });
    }

    /// Capture stops: the open utterance is dropped with no final (F13).
    fn stop(&mut self) {
        self.open = None;
        self.down = true;
    }

    /// Takes a request's answer; returns the events to send, in order.
    ///
    /// Once capture is down nothing more is emitted (SHOULD 2). A partial shows only while its own utterance is open: after
    /// its final, or once a later utterance has started, it would overwrite the final on the live line, so it is dropped.
    pub(crate) fn done(&mut self, done: Done) -> Vec<Event> {
        match done {
            Done::Partial { epoch, result } => {
                self.partial_in_flight = false;
                match result {
                    Err(error) => self.refused(&error),
                    Ok(text) => self.partial(epoch, text),
                }
            }
            Done::Final { .. } if self.down => Vec::new(),
            Done::Final { seq, voiced_ms, result } => {
                let mut events = Vec::new();
                match result {
                    Ok(text) => {
                        let keep = !text.is_empty() && keep_transcript(&text, voiced_ms);
                        self.ready.insert(seq, keep.then_some(text));
                    }
                    Err(error) => {
                        self.ready.insert(seq, None);
                        events = self.refused(&error);
                    }
                }
                events.extend(self.flush());
                events
            }
            Done::Vocab { plain, prompted } => match (plain, prompted) {
                (Ok(a), Ok(b)) if !a.is_empty() && a == b => vec![Event::Notice {
                    kind: "vocab_prompt_inert".into(),
                    detail: INERT_DETAIL.into(),
                }],
                _ => Vec::new(),
            },
        }
    }

    /// A partial's text, shown only while its utterance is open and capture is up (SHOULD 2).
    fn partial(&self, epoch: u64, text: String) -> Vec<Event> {
        let current = self.open.is_some() && epoch == self.epoch;
        if self.down || !current || text.is_empty() {
            Vec::new()
        } else {
            vec![transcript("partial", text)]
        }
    }

    /// The finals ready in order: a final is shown only when it is kept; a dropped one still takes its place in the order.
    fn flush(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        while let Some(entry) = self.ready.remove(&self.next_emit) {
            if let Some(text) = entry {
                events.push(transcript("final", text));
            }
            self.next_emit += 1;
        }
        events
    }

    /// A refused request: capture stops and the TUI is told once (F13).
    fn refused(&mut self, error: &ClientError) -> Vec<Event> {
        if self.down {
            return Vec::new();
        }
        self.stop();
        vec![stt_event(error)]
    }

    fn send_partial(&mut self) {
        let Some(stt) = self.stt.clone() else {
            return;
        };
        let Some(open) = self.open.as_ref() else {
            return;
        };
        let keep_from = open.pcm.len().saturating_sub(PARTIAL_CAP);
        let wav = wav::encode_mono16(&open.pcm[keep_from..], RATE);
        self.partial_in_flight = true;
        let epoch = self.epoch;
        self.spawn(move || {
            Msg::Stt(Done::Partial {
                epoch,
                result: clients::transcribe(&stt, &wav),
            })
        });
    }

    /// Runs one request on its own thread; its answer comes back as a message.
    fn spawn(&self, work: impl FnOnce() -> Msg + Send + 'static) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work());
        });
    }
}

/// The `transcript` event of a recognised text.
fn transcript(kind: &str, text: String) -> Event {
    Event::Transcript {
        kind: kind.into(),
        text,
    }
}

/// A front-end sample (-1..1) as 16-bit PCM for the WAV of a request.
#[expect(
    clippy::cast_possible_truncation,
    reason = "clamped to the 16-bit range before the cast"
)]
fn to_pcm(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16
}

#[cfg(test)]
mod tests {
    use super::{Done, Turn};
    use crate::clients::ClientError;
    use crate::protocol::Event;
    use std::sync::mpsc;

    /// The events as `kind: text` or `error kind`, for the assertions.
    fn shown(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .map(|event| match event {
                Event::Transcript { kind, text } => format!("{kind}: {text}"),
                Event::Error { kind, .. } => format!("error {kind}"),
                other => format!("{other:?}"),
            })
            .collect()
    }

    /// SHOULD 2 (review): a partial that answers after its utterance's final must emit nothing (it would overwrite the
    /// final on the live line).
    #[test]
    fn a_partial_arriving_after_the_final_emits_nothing() {
        let (tx, _rx) = mpsc::channel();
        let mut turn = Turn::new(None, tx);
        turn.start(0, 0);
        // No endpoint: the utterance closes here and no request goes out; the answers are fed by hand.
        turn.end(1000);
        let final_events = turn.done(Done::Final {
            seq: 0,
            voiced_ms: 1000,
            result: Ok("the final".into()),
        });
        assert_eq!(shown(&final_events), ["final: the final"]);
        let late = turn.done(Done::Partial {
            epoch: 1,
            result: Ok("the partial".into()),
        });
        assert!(
            late.is_empty(),
            "a partial after the final must not reach the TUI: {:?}",
            shown(&late)
        );
    }

    /// SHOULD 2 (review): once the speech service has refused a request (capture stopped), neither a partial nor a final
    /// still in flight emits anything.
    #[test]
    fn nothing_is_emitted_after_stt_down() {
        let (tx, _rx) = mpsc::channel();
        let mut turn = Turn::new(None, tx);
        let down = turn.done(Done::Final {
            seq: 0,
            voiced_ms: 1000,
            result: Err(ClientError::Refused),
        });
        assert_eq!(shown(&down), ["error stt_down"]);
        assert!(turn.is_down());
        let late_partial = turn.done(Done::Partial {
            epoch: 0,
            result: Ok("late partial".into()),
        });
        assert!(
            late_partial.is_empty(),
            "a partial after stt_down emits nothing: {:?}",
            shown(&late_partial)
        );
        let late_final = turn.done(Done::Final {
            seq: 1,
            voiced_ms: 1000,
            result: Ok("late final".into()),
        });
        assert!(
            late_final.is_empty(),
            "a final after stt_down emits nothing: {:?}",
            shown(&late_final)
        );
    }

    /// SHOULD 2 (review): a partial of an earlier utterance, answered after a later utterance has started, does not reach the
    /// live line; the partial of the open utterance does.
    #[test]
    fn a_partial_of_an_earlier_utterance_does_not_overwrite_the_open_one() {
        let (tx, _rx) = mpsc::channel();
        let mut turn = Turn::new(None, tx);
        turn.start(0, 0);
        turn.end(1000);
        turn.start(2000, 2000);
        let earlier = turn.done(Done::Partial {
            epoch: 1,
            result: Ok("the earlier utterance".into()),
        });
        assert!(
            earlier.is_empty(),
            "an earlier utterance's partial is dropped: {:?}",
            shown(&earlier)
        );
        let current = turn.done(Done::Partial {
            epoch: 2,
            result: Ok("the open utterance".into()),
        });
        assert_eq!(shown(&current), ["partial: the open utterance"]);
    }
}
