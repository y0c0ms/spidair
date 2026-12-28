//! The speech-to-text side of a session (design 5.1, 6.1; VM-12, VM-15, VM-20, VM-21, VM-22, F13). The audio of an open
//! utterance is kept in memory; a partial transcript goes out every 1.5 s while the user speaks; one final goes out per
//! utterance with at least 500 ms of voice; finals are emitted in utterance order; a refused final stops capture until the
//! same service takes it: the recording is kept and sent again. Requests run on their own threads and report back through
//! the helper's message channel.

use crate::clients::{self, ClientError, Stt, stt_event};
use crate::dsp::RATE;
use crate::endpoint::{keep_transcript, sent_to_stt};
use crate::protocol::Event;
use crate::rig::Msg;
use crate::synth;
use crate::wav;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Duration;

/// Audio kept before a start (1 s): the run of voiced frames that makes a start lies inside it.
const PRE_ROLL: usize = RATE as usize;
/// Audio kept from before the onset: 400 ms. A short first word ("Stop.", then a breath) is not five voiced frames in a
/// row, so the onset is found after it (operator, 2026-12-22: half sentences; reproduced 2026-12-24).
const LEAD_IN: u64 = RATE as u64 * 2 / 5;
/// The interval of partial transcripts while the user speaks: 1.5 s (VM-15).
const PARTIAL_EVERY: u64 = 24_000;
/// The most audio a partial sends: 20 s (VM-15).
const PARTIAL_CAP: usize = 20 * RATE as usize;
/// The longest wait before a refused recording is sent again; the first waits are 2, 4, 8 and 16 s.
const RETRY_MAX: Duration = Duration::from_secs(30);
/// How often a recording is sent again when the service answers, but with an error of the request's own (a 400, no text).
const REFUSALS: u32 = 2;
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
    /// Partials are asked for: until one fails (it is a preview; the final says whether the service is down).
    previews: bool,
}

/// A recording sent for its final and not answered with a text yet.
#[derive(Debug)]
struct Sent {
    wav: Arc<Vec<u8>>,
    voiced_ms: u64,
    /// How often it was refused.
    refused: u32,
}

/// The wait before a recording that was refused `refused` times is sent again.
fn retry_wait(refused: u32) -> Duration {
    Duration::from_secs(1 << refused.min(5)).min(RETRY_MAX)
}

/// Whether the service may take the same recording a little later: it is down, busy or slow.
fn passes(error: &ClientError) -> bool {
    error.fails_over() || matches!(error, ClientError::Status(408 | 429))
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
    /// The finals that wait for the ones before them: the text, if it is shown, and the utterance's voiced milliseconds.
    ready: BTreeMap<u64, Option<(String, u64)>>,
    /// The recordings not answered yet, by their order.
    sent: BTreeMap<u64, Sent>,
    /// The ones among them that were refused: while there are any, no new utterance is heard (F13).
    refused: BTreeSet<u64>,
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
            sent: BTreeMap::new(),
            refused: BTreeSet::new(),
            epoch: 0,
        }
    }

    /// Whether the speech service refused a recording that it has not taken since (F13).
    fn is_down(&self) -> bool {
        !self.refused.is_empty()
    }

    /// Whether the mic's frames are wanted: not while the service is down (F13), but an utterance that was open by then is
    /// heard to its end.
    pub(crate) fn listens(&self) -> bool {
        !self.is_down() || self.open.is_some()
    }

    /// The mic was closed for a frame (muted, a reply playing, the service down): the audio kept from before a start is
    /// dropped, so an utterance never holds what was said while it was closed.
    pub(crate) fn forget(&mut self) {
        self.tail.clear();
    }

    /// The audio of the open utterance.
    #[cfg(test)]
    pub(crate) fn heard(&self) -> Option<&[i16]> {
        self.open.as_ref().map(|open| open.pcm.as_slice())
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
            let wanted = self.open.as_ref().is_some_and(|open| open.previews);
            if voiced && wanted && !self.partial_in_flight && !self.is_down() {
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
            previews: true,
        });
    }

    /// An utterance ended with `voiced_ms` of voice: one final goes out when it has at least 500 ms (VM-12).
    pub(crate) fn end(&mut self, voiced_ms: u64) {
        let Some(open) = self.open.take() else {
            return;
        };
        if self.stt.is_none() || !sent_to_stt(voiced_ms) {
            return;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        let recording = Sent {
            wav: Arc::new(wav::encode_mono16(&open.pcm, RATE)),
            voiced_ms,
            refused: 0,
        };
        self.sent.insert(seq, recording);
        self.ask_final(seq, Duration::ZERO);
    }

    /// Sends the recording `seq` for its final, after `wait`.
    fn ask_final(&self, seq: u64, wait: Duration) {
        let (Some(stt), Some(sent)) = (self.stt.clone(), self.sent.get(&seq)) else {
            return;
        };
        let (wav, voiced_ms) = (Arc::clone(&sent.wav), sent.voiced_ms);
        self.spawn(move || {
            std::thread::sleep(wait);
            let result = clients::transcribe(&stt, &wav);
            Msg::Stt(Done::Final { seq, voiced_ms, result })
        });
    }

    /// Takes a request's answer; returns the events to send, in order.
    ///
    /// A partial shows only while its own utterance is open: after its final, or once a later utterance has started, it
    /// would overwrite the final on the live line, so it is dropped. A final waits for the refused ones before it.
    pub(crate) fn done(&mut self, done: Done) -> Vec<Event> {
        match done {
            Done::Partial { epoch, result } => {
                self.partial_in_flight = false;
                if let Ok(text) = result {
                    return self.partial(epoch, text);
                }
                if epoch == self.epoch
                    && let Some(open) = self.open.as_mut()
                {
                    open.previews = false;
                }
                Vec::new()
            }
            Done::Final { seq, voiced_ms, result } => {
                let mut events = match result {
                    Ok(text) => self.answered(seq, voiced_ms, text),
                    Err(error) => self.refuse(seq, &error),
                };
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
        if self.is_down() || !current || text.is_empty() {
            Vec::new()
        } else {
            vec![Event::Transcript {
                kind: "partial".into(),
                text,
                voiced_ms: None,
            }]
        }
    }

    /// The finals ready in order: a final is shown only when it is kept; a dropped one still takes its place in the order.
    fn flush(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        while let Some(entry) = self.ready.remove(&self.next_emit) {
            if let Some((text, voiced_ms)) = entry {
                events.push(Event::Transcript {
                    kind: "final".into(),
                    text,
                    voiced_ms: Some(voiced_ms),
                });
            }
            self.next_emit += 1;
        }
        events
    }

    /// The service took the recording `seq`: its text is shown, or that it held no words is said.
    fn answered(&mut self, seq: u64, voiced_ms: u64, text: String) -> Vec<Event> {
        if !text.is_empty() && keep_transcript(&text, voiced_ms) {
            return self.settle(seq, Some((text, voiced_ms)));
        }
        let mut events = self.settle(seq, None);
        events.push(Event::Notice {
            kind: "not_words".into(),
            detail: "the recogniser found no words".into(),
        });
        events
    }

    /// The recording `seq` has its answer (`None`: nothing to show). The TUI is told when the service works again.
    fn settle(&mut self, seq: u64, text: Option<(String, u64)>) -> Vec<Event> {
        self.sent.remove(&seq);
        self.ready.insert(seq, text);
        if self.refused.remove(&seq) && !self.is_down() {
            vec![Event::Notice {
                kind: "stt_up".into(),
                detail: "the speech service answers again".into(),
            }]
        } else {
            Vec::new()
        }
    }

    /// The service refused the recording `seq`: it is kept and sent again, to the same service, and the TUI is told once
    /// (F13). A recording that a working service will not take is given up after a few tries.
    fn refuse(&mut self, seq: u64, error: &ClientError) -> Vec<Event> {
        let told = self.is_down();
        let refused = self.sent.get_mut(&seq).map_or(0, |sent| {
            sent.refused += 1;
            sent.refused
        });
        if !passes(error) && refused > REFUSALS {
            let _ = self.settle(seq, None);
            return vec![Event::Error {
                kind: "stt_lost".into(),
                detail: error.to_string(),
            }];
        }
        self.refused.insert(seq);
        self.ask_final(seq, retry_wait(refused));
        if told { Vec::new() } else { vec![stt_event(error)] }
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
    use crate::clients::{ClientError, Endpoint, Stt};
    use crate::protocol::Event;
    use std::sync::{Arc, mpsc};

    /// The events as `kind: text` or `error kind`, for the assertions.
    fn shown(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .map(|event| match event {
                Event::Transcript { kind, text, .. } => format!("{kind}: {text}"),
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
        // The voice detector runs on: a new utterance is open, so only being down can stop its partial.
        turn.start(2000, 2000);
        let late_partial = turn.done(Done::Partial {
            epoch: 1,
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

    /// A speech service that is asked nothing: its port is closed, and the answers are fed by hand.
    fn with_service() -> Turn {
        let stt = Stt::new(Endpoint::parse("http://127.0.0.1:1").unwrap(), None, None);
        Turn::new(Some(Arc::new(stt)), mpsc::channel().0)
    }

    fn answer(turn: &mut Turn, seq: u64, result: Result<&str, ClientError>) -> Vec<String> {
        shown(&turn.done(Done::Final {
            seq,
            voiced_ms: 1000,
            result: result.map(str::to_owned),
        }))
    }

    /// Ten minutes of speech were lost to one timeout, and nothing was heard until voice was turned off and on.
    #[test]
    fn a_refused_final_is_kept_until_the_service_takes_it_and_then_capture_goes_on() {
        let mut turn = with_service();
        turn.start(0, 0);
        turn.end(1000);
        turn.start(2000, 2000);
        assert_eq!(answer(&mut turn, 0, Err(ClientError::Timeout)), ["error stt_down"]);
        assert!(turn.sent.contains_key(&0), "the recording is kept");
        assert!(turn.listens(), "the utterance being said is heard to its end");
        turn.end(1000);
        assert!(!turn.listens(), "F13: no new utterance while the service is down");
        assert_eq!(
            answer(&mut turn, 1, Err(ClientError::Refused)),
            Vec::<String>::new(),
            "told once"
        );
        assert!(
            answer(&mut turn, 1, Ok("the second")).is_empty(),
            "in order, and still down"
        );
        assert!(!turn.listens());
        let up = answer(&mut turn, 0, Ok("the first"));
        assert_eq!(up.len(), 3, "{up:?}");
        assert!(up[0].contains("stt_up"));
        assert_eq!(up[1..], ["final: the first", "final: the second"]);
        assert!(turn.listens() && turn.sent.is_empty(), "nothing is left");
    }

    #[test]
    fn a_recording_the_working_service_will_not_take_is_given_up_and_said() {
        let mut turn = with_service();
        turn.start(0, 0);
        turn.end(1000);
        assert_eq!(answer(&mut turn, 0, Err(ClientError::Status(400))), ["error stt_down"]);
        assert_eq!(
            answer(&mut turn, 0, Err(ClientError::Malformed("no text"))),
            Vec::<String>::new()
        );
        assert_eq!(answer(&mut turn, 0, Err(ClientError::Status(400))), ["error stt_lost"]);
        assert!(turn.listens() && turn.sent.is_empty());
        turn.start(2000, 2000);
        turn.end(1000);
        assert_eq!(
            answer(&mut turn, 1, Ok("next")),
            ["final: next"],
            "it holds nothing back"
        );
        // A service that is down is waited for, however long.
        turn.start(4000, 4000);
        turn.end(1000);
        for error in [500, 503, 429, 408] {
            answer(&mut turn, 2, Err(ClientError::Status(error)));
        }
        assert!(turn.sent.contains_key(&2) && !turn.listens());
    }

    /// The host judged a text by the latest utterance's length: a cough after a sentence dropped the sentence.
    #[test]
    fn a_final_carries_its_own_length_and_one_without_words_is_said() {
        let mut turn = with_service();
        let mut done = |seq, voiced_ms, text: &str| {
            turn.done(Done::Final {
                seq,
                voiced_ms,
                result: Ok(text.into()),
            })
        };
        assert_eq!(done(1, 600, "second"), [], "it waits for the first");
        let finals = done(0, 3000, "first");
        let lengths: Vec<_> = finals
            .iter()
            .map(|e| match e {
                Event::Transcript { voiced_ms, .. } => *voiced_ms,
                _ => None,
            })
            .collect();
        assert_eq!(lengths, [Some(3000), Some(600)]);
        for (seq, text) in [(2, ""), (3, "Thank you.")] {
            assert!(
                matches!(&done(seq, 600, text)[..], [Event::Notice { kind, .. }] if kind == "not_words"),
                "{text:?}"
            );
        }
    }

    #[test]
    fn the_waits_before_a_recording_is_sent_again_grow_to_half_a_minute() {
        let waits: Vec<u64> = (1..7).map(|n| super::retry_wait(n).as_secs()).collect();
        assert_eq!(waits, [2, 4, 8, 16, 30, 30]);
    }

    /// A partial is a preview: its failure is no reason to stop, and it says so to nobody.
    #[test]
    fn a_failed_partial_only_ends_the_previews_of_its_utterance() {
        let mut turn = with_service();
        turn.start(0, 0);
        let failed = |epoch| Done::Partial {
            epoch,
            result: Err(ClientError::Timeout),
        };
        assert_eq!(turn.done(failed(1)), []);
        assert!(turn.listens());
        assert_eq!(turn.open.as_ref().map(|o| o.previews), Some(false));
        turn.push(&[0.1; 512], 30_000, true);
        assert!(!turn.partial_in_flight, "no more previews of this one");
        turn.end(1000);
        turn.start(40_000, 40_000);
        assert_eq!(turn.done(failed(1)), [], "late, of the utterance before");
        assert_eq!(turn.open.as_ref().map(|o| o.previews), Some(true));
        turn.push(&[0.1; 512], 70_000, true);
        assert!(turn.partial_in_flight);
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
