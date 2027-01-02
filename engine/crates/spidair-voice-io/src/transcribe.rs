//! The speech-to-text side of a session (design 5.1, 6.1; VM-12, VM-15, VM-20, VM-21, VM-22, F13). The audio of an open
//! utterance is kept in memory; a partial transcript goes out every 1.5 s while the user speaks; one final goes out per
//! utterance with at least 500 ms of voice; finals are emitted in utterance order; a refused final stops capture until the
//! same service takes it: the recording is kept and sent again. Requests run on their own threads and report back through
//! the helper's message channel.

use crate::clients::{self, ClientError, Stt, stt_event};
use crate::dsp::RATE;
use crate::endpoint::{answer_sent_to_stt, keep_transcript, sent_to_stt};
use crate::protocol::Event;
use crate::rig::Msg;
use crate::synth;
use crate::wav;
use spidair_voice::echo::without_played;
use spidair_voice::transcript::{Over, over};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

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
/// A recogniser idle for this long may have been unloaded (llama-swap: after 300 s).
const REWARM_AFTER: Duration = Duration::from_secs(240);
/// This much quieter than the user's voice, in dB, and it is the rest of an echo. Measured behind the canceller
/// (2026-12-28, four rooms): his short answers over a reply were at most 4 dB under his voice without one, what was left
/// of the reply at least 11.
const FAINT_DB: f64 = 7.0;
/// The vocabulary prompt: the names of the engine's commands and views (design 6.1). The user's own file is P9.
const VOCAB_PROMPT: &str = "spidair, voice, settings, compact, resume, subagents, approve, cancel that";
/// The notice when the prompt changed no word (VM-21): it names the server setting that keeps text context.
const INERT_DETAIL: &str = "the vocabulary prompt changed no word on the speech server; the server keeps text context only with -mc above 0 (--max-context)";

/// The mic before the canceller is kept from this long before the utterance: it is a little ahead of what the canceller
/// gives.
const PLAIN_LEAD: usize = RATE as usize / 2;
/// What other programs play is kept from this long before: it is heard in the room later (a Bluetooth speaker), and a word
/// that the recording cuts in two is not recognised as the same.
const ROOM_LEAD: usize = RATE as usize * 2;
/// Other programs sound when this much of what they play is louder than [`ROOM_QUIET`]: 300 ms.
const ROOM_SOUNDS: usize = RATE as usize * 3 / 10;
/// About -50 dB of full scale, as the mean of the squares of 16-bit samples.
const ROOM_QUIET: i64 = 10_000;
/// The samples the loudness of what other programs play is looked at in.
const ROOM_BLOCK: usize = 512;

/// The words of a recording.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Words {
    text: String,
    /// Words that other programs played were in it, and are not in `text`.
    others: bool,
}

impl From<&str> for Words {
    fn from(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            others: false,
        }
    }
}

/// What is recorded beside the mic: its tail, and what belongs to the open utterance.
#[derive(Debug)]
struct Side {
    /// How much from before the utterance belongs to it, in samples.
    lead: usize,
    tail: VecDeque<i16>,
    kept: Vec<i16>,
}

impl Side {
    fn new(lead: usize) -> Self {
        Self {
            lead,
            tail: VecDeque::new(),
            kept: Vec::new(),
        }
    }

    fn push(&mut self, frame: &[i16], open: bool) {
        if open {
            self.kept.extend_from_slice(frame);
        }
        self.tail.extend(frame);
        let over = self.tail.len().saturating_sub(PRE_ROLL + self.lead);
        self.tail.drain(..over);
    }

    /// An utterance begins with the last `samples`.
    fn begin(&mut self, samples: usize) {
        let from = self.tail.len().saturating_sub(samples + self.lead);
        self.kept = self.tail.range(from..).copied().collect();
    }

    /// The audio beside the last `most` samples of the utterance.
    fn last(&self, most: usize) -> &[i16] {
        last(&self.kept, most.saturating_add(self.lead))
    }
}

fn last(samples: &[i16], most: usize) -> &[i16] {
    &samples[samples.len().saturating_sub(most)..]
}

/// A recording to recognise.
#[derive(Debug, Clone)]
struct Recording {
    wav: Arc<Vec<u8>>,
    /// What other programs played meanwhile, when they did.
    room: Option<Arc<Vec<u8>>>,
}

impl Recording {
    /// The user's words in it. With other programs playing, what they said is recognised too and taken out; while that is
    /// not known nothing is sent, and the recording is tried again.
    fn words(&self, stt: &Stt) -> Result<Words, ClientError> {
        let text = clients::transcribe(stt, &self.wav)?;
        let Some(room) = self.room.as_ref().filter(|_| !text.is_empty()) else {
            return Ok(Words { text, others: false });
        };
        let his = without_played(&text, &clients::transcribe(stt, room)?);
        Ok(Words {
            others: his.len() < text.trim().len(),
            text: his,
        })
    }
}

/// Whether something plays in `room`.
fn sounds(room: &[i16]) -> bool {
    let loud = room.chunks(ROOM_BLOCK).filter(|block| is_loud(block)).count();
    loud * ROOM_BLOCK >= ROOM_SOUNDS
}

/// Whether what is played is loud enough for the mic to hear it.
pub(crate) fn is_loud(played: &[i16]) -> bool {
    let energy: i64 = played.iter().map(|v| i64::from(*v) * i64::from(*v)).sum();
    energy > ROOM_QUIET * i64::try_from(played.len()).unwrap_or(i64::MAX)
}

/// What a speech-to-text request answered, with what it needs to be shown.
#[derive(Debug)]
pub(crate) enum Done {
    /// A partial of the utterance with epoch `epoch` (the number `start` gave it, SHOULD 2).
    Partial {
        epoch: u64,
        result: Result<Words, ClientError>,
    },
    /// The words of the open utterance, asked for in the pause number `pause`: its final, if nothing more comes.
    Early {
        pause: u64,
        result: Result<Words, ClientError>,
    },
    /// The final of an utterance: its order `seq` and its voiced milliseconds (the stock-phrase rule, F5).
    Final {
        seq: u64,
        voiced_ms: u64,
        result: Result<Words, ClientError>,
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
    /// What was asked for in the pause under way.
    early: Option<Early>,
    /// The utterance's id: the number its start opened it with (`epoch`), given on the wire.
    utt: u64,
    /// A reply sounded during it.
    over_reply: bool,
    /// It began over a reply: the samples of voice since then while nothing of the reply sounded.
    alone: Option<u64>,
    loudness: Loudness,
}

/// The words asked for in a pause (Agent Hub: the recogniser works while the silence is waited out, not after it).
#[derive(Debug)]
struct Early {
    pause: u64,
    text: Option<Words>,
}

/// The loudness of voiced frames.
#[derive(Debug, Default, Clone, Copy)]
struct Loudness {
    sum: f64,
    samples: u32,
}

impl Loudness {
    fn add(&mut self, frame: &[f32]) {
        self.sum += frame.iter().map(|v| f64::from(*v) * f64::from(*v)).sum::<f64>();
        self.samples += u32::try_from(frame.len()).unwrap_or(0);
    }

    /// In dB of full scale; none without a frame.
    fn db(self) -> Option<f64> {
        (self.sum > 0.0).then(|| 10.0 * (self.sum / f64::from(self.samples)).log10())
    }
}

/// Whether an utterance of `db` over a reply is far quieter than the user is without one.
fn far_below(db: f64, usual: f64) -> bool {
    db < usual - FAINT_DB
}

/// Whether a service last asked at `asked` may have gone to sleep by `now`.
pub(crate) fn asleep(asked: Option<Instant>, now: Instant, after: Duration) -> bool {
    asked.is_some_and(|at| now.saturating_duration_since(at) > after)
}

/// A final's text, with the voice in its utterance (see [`Event::Transcript`]).
#[derive(Debug)]
struct Heard {
    text: String,
    voiced_ms: u64,
    alone_ms: Option<u64>,
    faint: bool,
    /// The utterance it is the words of.
    utt: Option<u64>,
}

/// A recording sent for its final and not answered with a text yet.
#[derive(Debug)]
struct Sent {
    recording: Recording,
    voiced_ms: u64,
    alone_ms: Option<u64>,
    faint: bool,
    /// The utterance it is the words of: the one its start opened, so a recording sent again keeps it.
    utt: u64,
    /// How often it was refused.
    refused: u32,
}

/// The event of an utterance that has no final. `utt` is the utterance's id (see [`Event::Notice`]).
fn not_words(detail: &str, utt: Option<u64>) -> Event {
    Event::Notice {
        kind: "not_words".into(),
        detail: detail.into(),
        utt,
    }
}

/// The wait before a recording that was refused `refused` times is sent again.
pub(crate) fn retry_wait(refused: u32) -> Duration {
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
    /// What other programs play, and the mic before the echo canceller.
    room: Side,
    plain: Side,
    open: Option<Open>,
    partial_in_flight: bool,
    next_seq: u64,
    next_emit: u64,
    /// The finals that wait for the ones before them: the text, if it is shown, and the utterance's voiced milliseconds.
    ready: BTreeMap<u64, Option<Heard>>,
    /// The recordings not answered yet, by their order.
    sent: BTreeMap<u64, Sent>,
    /// The ones among them that were refused: while there are any, no new utterance is heard (F13).
    refused: BTreeSet<u64>,
    /// The pauses so far, and the finals that wait for the words asked for in one: pause number to order.
    pauses: u64,
    /// Whether nothing of a reply sounded in the last frame.
    alone: bool,
    /// The voiced frames in a row up to now, and how loud the user is when no reply plays, in dB.
    run: Loudness,
    usual_db: Option<f64>,
    awaited: BTreeMap<u64, u64>,
    /// When the service was last asked for something.
    asked: Option<Instant>,
    /// The number of the utterance `start` opened last: a partial carries it, so a partial of an earlier utterance is dropped.
    /// It is the utterance's id on the wire too (`utt`).
    epoch: u64,
}

impl Turn {
    /// The state for `stt` (None: no speech service is named, so nothing is sent).
    pub(crate) fn new(stt: Option<Arc<Stt>>, tx: Sender<Msg>) -> Self {
        Self {
            stt,
            tx,
            tail: VecDeque::with_capacity(PRE_ROLL),
            room: Side::new(ROOM_LEAD),
            plain: Side::new(PLAIN_LEAD),
            open: None,
            partial_in_flight: false,
            next_seq: 0,
            next_emit: 0,
            ready: BTreeMap::new(),
            sent: BTreeMap::new(),
            refused: BTreeSet::new(),
            pauses: 0,
            alone: true,
            run: Loudness::default(),
            usual_db: None,
            awaited: BTreeMap::new(),
            asked: None,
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

    /// The settings name another service from now on. What was sent goes on with it.
    pub(crate) fn set_service(&mut self, stt: Option<Arc<Stt>>) {
        self.stt = stt;
    }

    /// Asks whether `window`, which ends at sample `at` of utterance `utt`, is the user. False when nothing was asked:
    /// no service, or none that has named a speaker.
    pub(crate) fn ask_speaker(&self, utt: u64, at: u64, window: &[i16]) -> bool {
        let Some(stt) = self.stt.clone().filter(|stt| stt.scores_speakers()) else {
            return false;
        };
        let (tx, wav) = (self.tx.clone(), wav::encode_mono16(window, RATE));
        std::thread::spawn(move || {
            let him = clients::speaker(&stt, &wav).unwrap_or_default();
            let _ = tx.send(Msg::Speaker(utt, at, him));
        });
        true
    }

    /// The utterance is in a pause (called for each of its frames): its words so far are asked for, once.
    pub(crate) fn pause(&mut self) {
        let Some(open) = self.open.as_ref().filter(|open| open.early.is_none() && open.previews) else {
            return;
        };
        let Some(stt) = self.stt.clone().filter(|_| self.refused.is_empty()) else {
            return;
        };
        let recording = self.recording(open, usize::MAX);
        self.pauses += 1;
        let pause = self.pauses;
        if let Some(open) = self.open.as_mut() {
            open.early = Some(Early { pause, text: None });
        }
        self.asked = Some(Instant::now());
        self.spawn(move || {
            Msg::Stt(Done::Early {
                pause,
                result: recording.words(&stt),
            })
        });
    }

    /// The user went on: what was asked for in the pause is not all he says.
    pub(crate) fn go_on(&mut self) {
        if let Some(open) = self.open.as_mut() {
            open.early = None;
        }
    }

    /// How the open utterance sounds in its pause.
    pub(crate) fn over(&self) -> Over {
        let early = self.open.as_ref().and_then(|open| open.early.as_ref());
        early
            .and_then(|e| e.text.as_ref())
            .map_or(Over::Unsure, |words| over(&words.text))
    }

    /// Loads a recogniser that may have been unloaded, while the user still speaks.
    fn wake(&mut self, now: Instant) {
        let idle = asleep(self.asked, now, REWARM_AFTER);
        if let Some(stt) = self.stt.clone().filter(|_| idle) {
            self.asked = Some(now);
            std::thread::spawn(move || {
                let _ = clients::transcribe(&stt, &wav::encode_mono16(&vec![0; RATE as usize], RATE));
            });
        }
    }

    /// The mic was closed for a frame (muted, a reply playing, the service down): the audio kept from before a start is
    /// dropped, so an utterance never holds what was said while it was closed.
    pub(crate) fn forget(&mut self) {
        self.tail.clear();
        self.plain.tail.clear();
    }

    /// What other programs play, as the speakers get it.
    pub(crate) fn push_room(&mut self, frame: &[i16]) {
        self.room.push(frame, self.open.is_some());
    }

    /// The mic before the echo canceller.
    pub(crate) fn push_plain(&mut self, frame: &[i16]) {
        self.plain.push(frame, self.open.is_some());
    }

    /// The last `most` samples of `open`, to be recognised. While other programs play it is the mic before the canceller,
    /// which takes a part of the user's voice out with them: of 78 words said over music 77 were right without it and 39
    /// behind it, over a talk 77 and 64 (2026-12-28). Over a reply it is what the canceller leaves.
    fn recording(&self, open: &Open, most: usize) -> Recording {
        let room = self.room.last(most);
        let others = sounds(room);
        let plain = Some(self.plain.last(most)).filter(|plain| others && !open.over_reply && !plain.is_empty());
        Recording {
            wav: Arc::new(wav::encode_mono16(plain.unwrap_or_else(|| last(&open.pcm, most)), RATE)),
            room: others.then(|| Arc::new(wav::encode_mono16(room, RATE))),
        }
    }

    /// Whether nothing of a reply sounded in the last frame.
    #[cfg(test)]
    pub(crate) fn is_alone(&self) -> bool {
        self.alone
    }

    /// What was recorded beside the utterance opened last: what other programs play, and the plain mic.
    #[cfg(test)]
    pub(crate) fn beside(&self) -> (&[i16], &[i16]) {
        (&self.room.kept, &self.plain.kept)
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
    /// `alone`: nothing of a reply sounds in the room.
    pub(crate) fn push(&mut self, frame: &[f32], start: u64, voiced: bool, alone: bool) {
        let pcm = pcm(frame);
        self.alone = alone;
        if voiced {
            self.run.add(frame);
        } else {
            self.run = Loudness::default();
        }
        if let Some(open) = self.open.as_mut() {
            if voiced {
                open.loudness.add(frame);
            }
            open.over_reply |= !alone;
            if let Some(samples) = open.alone.as_mut().filter(|_| voiced && alone) {
                *samples += frame.len() as u64;
            }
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

    /// The id of the open utterance, if one is open.
    pub(crate) fn open_utt(&self) -> Option<u64> {
        self.open.as_ref().map(|open| open.utt)
    }

    /// An utterance starts at `onset`; `now` is the end of the current frame. Its audio starts with the pre-roll. Returns
    /// its id.
    pub(crate) fn start(&mut self, onset: u64, now: u64) -> u64 {
        self.epoch += 1;
        let samples = usize::try_from(now.saturating_sub(onset) + LEAD_IN).unwrap_or(usize::MAX);
        let take = samples.min(self.tail.len());
        let pcm: Vec<i16> = self.tail.iter().skip(self.tail.len() - take).copied().collect();
        self.room.begin(take);
        self.plain.begin(take);
        self.open = Some(Open {
            pcm,
            over_reply: !self.alone,
            next_partial: onset + PARTIAL_EVERY,
            previews: true,
            early: None,
            utt: self.epoch,
            alone: (!self.alone).then_some(0),
            loudness: self.run,
        });
        self.wake(Instant::now());
        self.epoch
    }

    /// An utterance ended with `voiced_ms` of voice: one final goes out when it has at least 500 ms (VM-12), or as much as
    /// a "yes" when it may answer a reply (`answers`). The events to send now: the final, when the pause gave it already.
    pub(crate) fn end(&mut self, voiced_ms: u64, answers: bool) -> Vec<Event> {
        let Some(open) = self.open.take() else {
            return Vec::new();
        };
        if self.stt.is_none() {
            return Vec::new();
        }
        if !(sent_to_stt(voiced_ms) || answers && answer_sent_to_stt(voiced_ms)) {
            return vec![not_words("too short for words", Some(open.utt))];
        }
        let faint = self.is_faint(&open);
        let seq = self.next_seq;
        self.next_seq += 1;
        let recording = Sent {
            recording: self.recording(&open, usize::MAX),
            voiced_ms,
            alone_ms: open.alone.map(|samples| samples * 1000 / u64::from(RATE)),
            faint,
            utt: open.utt,
            refused: 0,
        };
        self.sent.insert(seq, recording);
        match open.early {
            Some(Early { text: Some(text), .. }) => {
                let mut events = self.answered(seq, voiced_ms, text);
                events.extend(self.flush());
                return events;
            }
            Some(Early { pause, text: None }) => {
                self.awaited.insert(pause, seq);
            }
            None => {
                self.asked = Some(Instant::now());
                self.ask_final(seq, Duration::ZERO);
            }
        }
        Vec::new()
    }

    /// Whether an utterance over a reply is far quieter than the user; one without a reply says how loud he is.
    fn is_faint(&mut self, open: &Open) -> bool {
        let Some(db) = open.loudness.db() else {
            return false;
        };
        if open.alone.is_some() {
            return self.usual_db.is_some_and(|usual| far_below(db, usual));
        }
        // He moves about: the last few utterances count.
        self.usual_db = Some(self.usual_db.map_or(db, |usual| f64::midpoint(usual, db)));
        false
    }

    /// The words asked for in pause `pause`: the final of an utterance that has ended since, or how the open one sounds.
    fn early(&mut self, pause: u64, result: Result<Words, ClientError>) -> Vec<Event> {
        if let Some(seq) = self.awaited.remove(&pause) {
            let voiced_ms = self.sent.get(&seq).map_or(0, |sent| sent.voiced_ms);
            return self.done(Done::Final { seq, voiced_ms, result });
        }
        let epoch = self.epoch;
        let Some(open) = self
            .open
            .as_mut()
            .filter(|open| open.early.as_ref().is_some_and(|e| e.pause == pause))
        else {
            return Vec::new();
        };
        let Ok(text) = result else {
            // The final is asked for when the utterance ends, and says what is wrong.
            open.early = None;
            open.previews = false;
            return Vec::new();
        };
        if let Some(early) = open.early.as_mut() {
            early.text = Some(text.clone());
        }
        self.partial(epoch, text)
    }

    /// Sends the recording `seq` for its final, after `wait`.
    fn ask_final(&self, seq: u64, wait: Duration) {
        let (Some(stt), Some(sent)) = (self.stt.clone(), self.sent.get(&seq)) else {
            return;
        };
        let (recording, voiced_ms) = (sent.recording.clone(), sent.voiced_ms);
        self.spawn(move || {
            std::thread::sleep(wait);
            let result = recording.words(&stt);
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
            Done::Early { pause, result } => self.early(pause, result),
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
                    utt: None,
                }],
                _ => Vec::new(),
            },
        }
    }

    /// A partial's text, shown only while its utterance is open and capture is up (SHOULD 2).
    fn partial(&self, epoch: u64, Words { text, .. }: Words) -> Vec<Event> {
        let current = self.open.is_some() && epoch == self.epoch;
        if self.is_down() || !current || text.is_empty() {
            Vec::new()
        } else {
            vec![Event::Transcript {
                kind: "partial".into(),
                text,
                voiced_ms: None,
                alone_ms: None,
                faint: false,
                utt: None,
            }]
        }
    }

    /// The finals ready in order: a final is shown only when it is kept; a dropped one still takes its place in the order.
    fn flush(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        while let Some(entry) = self.ready.remove(&self.next_emit) {
            if let Some(Heard {
                text,
                voiced_ms,
                alone_ms,
                faint,
                utt,
            }) = entry
            {
                events.push(Event::Transcript {
                    kind: "final".into(),
                    text,
                    voiced_ms: Some(voiced_ms),
                    alone_ms,
                    faint,
                    utt,
                });
            }
            self.next_emit += 1;
        }
        events
    }

    /// The service took the recording `seq`: its text is shown, or that it held no words is said.
    fn answered(&mut self, seq: u64, voiced_ms: u64, Words { text, others }: Words) -> Vec<Event> {
        let (utt, alone_ms, faint) = self
            .sent
            .get(&seq)
            .map_or((None, None, false), |sent| (Some(sent.utt), sent.alone_ms, sent.faint));
        if !text.is_empty() && keep_transcript(&text, voiced_ms) {
            return self.settle(
                seq,
                Some(Heard {
                    text,
                    voiced_ms,
                    alone_ms,
                    faint,
                    utt,
                }),
            );
        }
        let mut events = self.settle(seq, None);
        events.push(if others {
            Event::Notice {
                kind: "other_audio".into(),
                detail: "another program played it".into(),
                utt,
            }
        } else {
            not_words("the recogniser found no words", utt)
        });
        events
    }

    /// The recording `seq` has its answer (`None`: nothing to show). The TUI is told when the service works again.
    fn settle(&mut self, seq: u64, text: Option<Heard>) -> Vec<Event> {
        self.sent.remove(&seq);
        self.ready.insert(seq, text);
        if self.refused.remove(&seq) && !self.is_down() {
            vec![Event::Notice {
                kind: "stt_up".into(),
                detail: "the speech service answers again".into(),
                utt: None,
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
        let recording = self.recording(open, PARTIAL_CAP);
        self.partial_in_flight = true;
        let epoch = self.epoch;
        self.spawn(move || {
            Msg::Stt(Done::Partial {
                epoch,
                result: recording.words(&stt),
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

/// A front-end frame as 16-bit samples.
pub(crate) fn pcm(frame: &[f32]) -> Vec<i16> {
    frame.iter().map(|v| to_pcm(*v)).collect()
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
    use super::{Done, Over, Turn};
    use crate::clients::{ClientError, Endpoint, Stt};
    use crate::protocol::Event;
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};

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
        turn.end(1000, false);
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

    /// A recogniser that gives `answers` one after the other.
    fn recogniser(answers: &'static [&'static str]) -> Stt {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for (stream, answer) in listener.incoming().zip(answers) {
                recognise(stream.unwrap(), answer);
            }
        });
        Stt::new(
            Endpoint::parse(&format!("http://127.0.0.1:{port}")).unwrap(),
            None,
            None,
        )
    }

    fn recognise(mut stream: std::net::TcpStream, answer: &str) {
        use std::io::{Read as _, Write as _};
        let (mut request, mut chunk) = (Vec::new(), [0; 4096]);
        while !request.ends_with(b"boundary--\r\n") {
            let n = stream.read(&mut chunk).unwrap();
            request.extend_from_slice(&chunk[..n]);
        }
        write!(stream, "HTTP/1.1 200 OK\r\n\r\n{{\"text\":\"{answer}\"}}").unwrap();
    }

    /// An utterance of a second, which the canceller leaves at 1000, the plain mic hears at 2000 and in which other
    /// programs play at `room`.
    fn over_others(room: i16, over_reply: bool) -> Turn {
        let mut turn = with_service();
        for i in 0..128 {
            if i == 112 {
                turn.start(111 * 512, 112 * 512);
            }
            turn.push_room(&[room; 512]);
            turn.push_plain(&[2000; 512]);
            turn.push(&[1000.0 / 32767.0; 512], i * 512, true, !over_reply);
        }
        turn
    }

    /// The operator, 28 December 2026: a podcast in his browser became his prompts.
    #[test]
    fn with_other_programs_playing_the_plain_mic_and_what_they_play_are_recognised() {
        let recording = |turn: &Turn, most| turn.recording(turn.open.as_ref().unwrap(), most);
        let level = |wav: &[u8]| i16::from_le_bytes([wav[44], wav[45]]);
        let samples = |wav: &[u8]| (wav.len() - 44) / 2;
        let alone = recording(&over_others(50, false), usize::MAX);
        assert_eq!((level(&alone.wav), alone.room), (1000, None), "nothing else sounds");
        let turn = over_others(3000, false);
        let over = recording(&turn, usize::MAX);
        let room = over.room.unwrap();
        assert_eq!((level(&over.wav), level(&room)), (2000, 3000));
        // The mic from half a second before its audio, which begins 400 ms before the onset, and the others from two.
        let own = turn.heard().unwrap().len();
        assert_eq!((samples(&over.wav), samples(&room)), (own + 8000, own + 32_000));
        let last = recording(&turn, 4000);
        assert_eq!((samples(&last.wav), samples(&last.room.unwrap())), (12_000, 36_000));
        let reply = recording(&over_others(3000, true), usize::MAX);
        assert_eq!(level(&reply.wav), 1000, "the plain mic would hold the reply");
        assert!(reply.room.is_some());
    }

    /// A reply that starts while the user is speaking: his voice is then taken from the canceller's side again.
    #[test]
    fn a_reply_that_starts_during_an_utterance_makes_it_an_utterance_over_a_reply() {
        let mut turn = with_service();
        for i in 0..64 {
            if i == 16 {
                turn.start(15 * 512, 16 * 512);
            }
            turn.push_room(&[3000; 512]);
            turn.push_plain(&[2000; 512]);
            // No reply at first; it starts at frame 30.
            turn.push(&[1000.0 / 32767.0; 512], i * 512, true, i < 30);
        }
        let recording = turn.recording(turn.open.as_ref().unwrap(), usize::MAX);
        let level = i16::from_le_bytes([recording.wav[44], recording.wav[45]]);
        assert_eq!(level, 1000, "what the canceller leaves, not the plain mic");
    }

    #[test]
    fn the_plain_mic_of_a_time_it_was_closed_is_kept_nowhere() {
        let mut turn = with_service();
        turn.push_plain(&[2000; 512]);
        turn.push_room(&[3000; 512]);
        turn.forget();
        turn.start(512, 512);
        assert_eq!(turn.plain.last(usize::MAX), [0i16; 0]);
        assert_eq!(turn.room.last(usize::MAX).len(), 512);
        for _ in 0..60 {
            turn.push_plain(&[1; 512]);
        }
        assert_eq!(
            turn.plain.tail.len(),
            super::PRE_ROLL + super::PLAIN_LEAD,
            "a tail, not more"
        );
    }

    #[test]
    fn a_program_sounds_from_three_tenths_of_a_second_on() {
        let mut room = vec![0; 16_000];
        room[..9 * 512].fill(3000);
        assert!(!super::sounds(&room), "a message tone");
        room[9 * 512..10 * 512].fill(-3000);
        assert!(super::sounds(&room));
        assert!(!super::sounds(&vec![100; 16_000]) && super::sounds(&vec![101; 16_000]));
    }

    #[test]
    fn the_words_another_program_said_are_taken_out_and_said_to_be() {
        let recording = |room: bool| super::Recording {
            wav: Arc::new(crate::wav::encode_mono16(&[1; 512], 16_000)),
            room: room.then(|| Arc::new(crate::wav::encode_mono16(&[2; 512], 16_000))),
        };
        let words = |answers, room| {
            let words = recording(room).words(&recogniser(answers)).unwrap();
            (words.text, words.others)
        };
        assert_eq!(
            words(&["Stop the build.", ""], false),
            ("Stop the build.".to_owned(), false)
        );
        assert_eq!(
            words(&["Stop the build. ", "the light of asia"], true),
            ("Stop the build.".to_owned(), false)
        );
        assert_eq!(
            words(
                &["The light of Asia and I", "the light of asia and i read in that"],
                true
            ),
            (String::new(), true)
        );
        let mixed = &[
            "the light of Asia Stop the build now.",
            "the light of asia and i read in that",
        ];
        assert_eq!(words(mixed, true), ("Stop the build now.".to_owned(), true));
    }

    /// Without the words of the podcast it cannot be told from the user: it is not sent as his.
    #[test]
    fn while_it_is_not_known_what_another_program_said_nothing_is_sent() {
        let recording = super::Recording {
            wav: Arc::new(crate::wav::encode_mono16(&[1; 512], 16_000)),
            room: Some(Arc::new(crate::wav::encode_mono16(&[2; 512], 16_000))),
        };
        assert!(recording.words(&recogniser(&["The light of Asia"])).is_err());
    }

    #[test]
    fn an_utterance_that_was_another_program_is_no_message_and_says_so() {
        let mut turn = with_service();
        turn.start(0, 0);
        turn.end(1000, false);
        let words = |text: &str| super::Words {
            text: text.to_owned(),
            others: true,
        };
        let mut done = |seq, text| {
            let events = turn.done(Done::Final {
                seq,
                voiced_ms: 1000,
                result: Ok(words(text)),
            });
            events
                .into_iter()
                .map(|event| match event {
                    Event::Notice { kind, .. } => kind,
                    Event::Transcript { text, .. } => text,
                    other => format!("{other:?}"),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(done(0, ""), ["other_audio"]);
        assert_eq!(done(1, "Stop the build."), ["Stop the build."]);
    }

    /// The utterance id each notice and final of `events` names (None for the rest).
    fn ids(events: &[Event]) -> Vec<Option<u64>> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Notice { kind, utt, .. } if kind != "stt_up" => Some(*utt),
                Event::Transcript { kind, utt, .. } if kind == "final" => Some(*utt),
                _ => None,
            })
            .collect()
    }

    /// F1: a notice names the utterance it is about, at once, and so does its final, which comes after the utterances
    /// that follow it: the host matches by these ids and by nothing else.
    #[test]
    fn an_early_notice_and_a_late_final_name_their_own_utterance() {
        let mut turn = with_service();
        turn.start(0, 0);
        assert_eq!(
            ids(&turn.end(100, false)),
            [Some(1)],
            "a cough is said with its id, at once"
        );
        turn.start(2000, 2000);
        assert!(turn.end(1000, false).is_empty(), "its final is asked for");
        turn.start(4000, 4000);
        assert_eq!(turn.end(1000, false), Vec::new());
        // the later final comes first and waits for the earlier one; the finals come in order
        assert_eq!(
            ids(&turn.done(Done::Final {
                seq: 1,
                voiced_ms: 1000,
                result: Ok("second".into())
            })),
            []
        );
        let finals = turn.done(Done::Final {
            seq: 0,
            voiced_ms: 1000,
            result: Ok("first".into()),
        });
        assert_eq!(ids(&finals), [Some(2), Some(3)], "{finals:?}");
    }

    /// The end of speech names the utterance that is open: the one its start opened.
    #[test]
    fn the_open_utterance_is_the_one_that_started_until_it_ends() {
        let mut turn = with_service();
        assert_eq!(turn.open_utt(), None);
        for onset in [0, 2000] {
            let utt = turn.start(onset, onset);
            assert_eq!(turn.open_utt(), Some(utt));
            turn.end(100, false);
            assert_eq!(turn.open_utt(), None);
        }
    }

    /// F1: a recording the service refused and took later keeps the id of its own start, though another utterance
    /// began meanwhile; so does an utterance whose words were asked for in its pause.
    #[test]
    fn a_recording_sent_again_and_a_pause_keep_their_own_id() {
        let mut turn = with_service();
        turn.start(0, 0);
        turn.end(1000, false);
        turn.start(2000, 2000);
        let refused = turn.done(Done::Final {
            seq: 0,
            voiced_ms: 1000,
            result: Err(ClientError::Timeout),
        });
        assert_eq!(shown(&refused), ["error stt_down"]);
        let taken = turn.done(Done::Final {
            seq: 0,
            voiced_ms: 1000,
            result: Ok("the first".into()),
        });
        assert_eq!(ids(&taken), [Some(1)], "the id of its start, not of the open utterance");
        turn.end(1000, false);
        let second = turn.done(Done::Final {
            seq: 1,
            voiced_ms: 1000,
            result: Ok("second".into()),
        });
        assert_eq!(ids(&second), [Some(2)]);
        turn.start(4000, 4000);
        turn.pause();
        turn.done(Done::Early {
            pause: 1,
            result: Ok("the third".into()),
        });
        let finals = turn.end(1000, false);
        assert_eq!(
            ids(&finals),
            [Some(3)],
            "the pause's words carry the id of their utterance"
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
            result: result.map(super::Words::from),
        }))
    }

    /// Ten minutes of speech were lost to one timeout, and nothing was heard until voice was turned off and on.
    #[test]
    fn a_refused_final_is_kept_until_the_service_takes_it_and_then_capture_goes_on() {
        let mut turn = with_service();
        turn.start(0, 0);
        turn.end(1000, false);
        turn.start(2000, 2000);
        assert_eq!(answer(&mut turn, 0, Err(ClientError::Timeout)), ["error stt_down"]);
        assert!(turn.sent.contains_key(&0), "the recording is kept");
        assert!(turn.listens(), "the utterance being said is heard to its end");
        turn.end(1000, false);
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
        turn.end(1000, false);
        assert_eq!(answer(&mut turn, 0, Err(ClientError::Status(400))), ["error stt_down"]);
        assert_eq!(
            answer(&mut turn, 0, Err(ClientError::Malformed("no text"))),
            Vec::<String>::new()
        );
        assert_eq!(answer(&mut turn, 0, Err(ClientError::Status(400))), ["error stt_lost"]);
        assert!(turn.listens() && turn.sent.is_empty());
        turn.start(2000, 2000);
        turn.end(1000, false);
        assert_eq!(
            answer(&mut turn, 1, Ok("next")),
            ["final: next"],
            "it holds nothing back"
        );
        // A service that is down is waited for, however long.
        turn.start(4000, 4000);
        turn.end(1000, false);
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

    /// Agent Hub: the words are recognised in the pause, so they are there when the silence is over.
    #[test]
    fn the_words_of_the_pause_are_the_final_when_nothing_more_was_said() {
        let early = |pause, text: &str| Done::Early {
            pause,
            result: Ok(text.into()),
        };
        let mut turn = with_service();
        turn.start(0, 0);
        turn.pause();
        turn.pause();
        assert_eq!(turn.pauses, 1, "asked once in a pause");
        assert_eq!(turn.over(), Over::Unsure);
        assert_eq!(
            shown(&turn.done(early(1, "Check the pods."))),
            ["partial: Check the pods."]
        );
        assert_eq!(turn.over(), Over::Done);
        // He goes on: those were not all the words.
        turn.go_on();
        assert_eq!(turn.over(), Over::Unsure);
        turn.pause();
        assert_eq!(turn.done(early(1, "late")), [], "of the pause before");
        turn.done(early(2, "Check the pods and the logs."));
        assert_eq!(shown(&turn.end(1000, false)), ["final: Check the pods and the logs."]);
        assert!(turn.sent.is_empty() && turn.awaited.is_empty());
    }

    #[test]
    fn a_pause_whose_words_come_late_or_not_at_all_still_gives_a_final() {
        let mut turn = with_service();
        // The silence is over first: the answer is the final when it comes.
        turn.start(0, 0);
        turn.pause();
        assert_eq!(turn.end(1000, false), []);
        let words = Done::Early {
            pause: 1,
            result: Ok("And now?".into()),
        };
        assert_eq!(shown(&turn.done(words)), ["final: And now?"]);
        // It failed: the final is asked for at the end, and says what is wrong.
        turn.start(20_000, 20_000);
        turn.pause();
        let failed = Done::Early {
            pause: 2,
            result: Err(ClientError::Timeout),
        };
        assert_eq!(turn.done(failed), []);
        turn.pause();
        assert_eq!(turn.pauses, 2, "not asked again and again");
        assert_eq!(turn.end(1000, false), []);
        assert!(turn.sent.contains_key(&1));
        assert_eq!(answer(&mut turn, 1, Err(ClientError::Timeout)), ["error stt_down"]);
    }

    /// What was heard over a reply is told apart by what is heard once the reply waits: the user goes on, an echo does not.
    #[test]
    fn a_final_that_began_over_a_reply_says_how_much_was_said_without_it() {
        let alone = |over: &[bool]| {
            let mut turn = with_service();
            turn.push(&[0.1; 512], 0, true, !over[0]);
            turn.start(0, 512);
            for (i, over) in (1u64..).zip(&over[1..]) {
                turn.push(&[0.1; 512], i * 512, true, !over);
                turn.push(&[0.1; 512], i * 512, false, true);
            }
            turn.end(1000, false);
            let finals = turn.done(Done::Final {
                seq: 0,
                voiced_ms: 1000,
                result: Ok("words".into()),
            });
            match &finals[..] {
                [Event::Transcript { alone_ms, .. }] => *alone_ms,
                other => panic!("one final: {other:?}"),
            }
        };
        assert_eq!(alone(&[false, false, true]), None, "it began with no reply");
        assert_eq!(alone(&[true, true, true]), Some(0));
        assert_eq!(alone(&[true, true, false, false]), Some(64));
    }

    /// "Yeah." was what the recogniser made of the rest of a reply: the words do not tell it from an answer, how loud it is
    /// does.
    #[test]
    fn a_final_over_a_reply_says_whether_it_was_far_quieter_than_the_user() {
        let mut turn = with_service();
        let mut said = |level: f32, over: bool| {
            (0..5).for_each(|i| turn.push(&[level; 512], i * 512, true, !over));
            turn.start(0, 5 * 512);
            (5..8).for_each(|i| turn.push(&[level; 512], i * 512, true, !over));
            // Silence is not part of how loud it was.
            turn.push(&[0.0; 512], 8 * 512, false, true);
            let seq = turn.next_seq;
            turn.end(1000, true);
            let done = turn.done(Done::Final {
                seq,
                voiced_ms: 1000,
                result: Ok("Yeah.".into()),
            });
            matches!(&done[..], [Event::Transcript { faint: true, .. }])
        };
        assert!(!said(0.001, true), "how loud he is, is not known yet");
        assert!(!said(0.1, false));
        assert!(!said(0.05, true), "6 dB less");
        assert!(said(0.04, true), "8 dB less");
        assert!(!said(0.04, false), "with no reply it is always his");
        assert!(!said(0.04, true), "he speaks lower now");
    }

    #[test]
    fn loudness_is_in_db_of_full_scale_and_seven_less_is_faint() {
        let mut loudness = super::Loudness::default();
        assert_eq!(loudness.db(), None, "nothing was heard");
        loudness.add(&[0.0; 512]);
        assert_eq!(loudness.db(), None, "silence has no loudness");
        let mut loudness = super::Loudness::default();
        loudness.add(&[0.1; 512]);
        loudness.add(&[0.1; 512]);
        assert!(loudness.db().is_some_and(|db| (db + 20.0).abs() < 1e-3), "{loudness:?}");
        assert!(!super::far_below(-27.0, -20.0));
        assert!(super::far_below(-27.1, -20.0));
    }

    /// A recogniser that was unloaded meanwhile took seconds for the first words.
    #[test]
    fn a_recogniser_that_was_idle_is_woken_while_the_user_speaks() {
        let t = Instant::now();
        let after = super::REWARM_AFTER;
        assert!(
            !super::asleep(None, t, after),
            "it was never asked: the start-up check is under way"
        );
        assert!(!super::asleep(Some(t), t + after, after));
        assert!(super::asleep(Some(t), t + after + Duration::from_millis(1), after));
        let mut turn = with_service();
        turn.asked = Some(t);
        turn.wake(t + after);
        assert_eq!(turn.asked, Some(t), "left alone");
        turn.wake(t + after * 2);
        assert_eq!(turn.asked, Some(t + after * 2), "asked, once");
    }

    #[test]
    fn another_speech_service_is_used_from_the_next_utterance_on() {
        let mut turn = Turn::new(None, mpsc::channel().0);
        turn.start(0, 0);
        turn.end(1000, false);
        assert!(turn.sent.is_empty(), "there is none");
        turn.set_service(with_service().stt);
        turn.start(0, 0);
        turn.end(1000, false);
        assert_eq!(turn.sent.len(), 1);
    }

    #[test]
    fn a_short_utterance_is_recognised_only_as_an_answer() {
        let mut turn = with_service();
        for (voiced, answers, sent) in [(499, false, 0), (199, true, 0), (200, true, 1), (500, false, 2)] {
            turn.start(0, 0);
            let told = turn.end(voiced, answers);
            assert_eq!(turn.sent.len(), sent, "{voiced} {answers}");
            assert_eq!(
                told.is_empty(),
                voiced == 200 || voiced == 500,
                "it is said that it was no words"
            );
        }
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
        turn.push(&[0.1; 512], 30_000, true, true);
        assert!(!turn.partial_in_flight, "no more previews of this one");
        turn.end(1000, false);
        turn.start(40_000, 40_000);
        assert_eq!(turn.done(failed(1)), [], "late, of the utterance before");
        assert_eq!(turn.open.as_ref().map(|o| o.previews), Some(true));
        turn.push(&[0.1; 512], 70_000, true, true);
        assert!(turn.partial_in_flight);
    }

    /// SHOULD 2 (review): a partial of an earlier utterance, answered after a later utterance has started, does not reach the
    /// live line; the partial of the open utterance does.
    #[test]
    fn a_partial_of_an_earlier_utterance_does_not_overwrite_the_open_one() {
        let (tx, _rx) = mpsc::channel();
        let mut turn = Turn::new(None, tx);
        turn.start(0, 0);
        turn.end(1000, false);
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
