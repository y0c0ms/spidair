//! Hold to speak: one recording, written down once. With voice mode off it is all the helper does, from `open` with the
//! mode `dictation` until `dictate` up, and only the microphone is opened: no output, no echo canceller, no voice
//! detector. With voice mode on `dictate` starts it on the mic that is open already, and the conversation is muted until
//! it ends. The prompt's dictation of Agent Hub works the same way, and its rules are kept here: what is too quiet is not
//! sent, what a recogniser invents for silence is not shown, five minutes is the longest.
//!
//! What it says, each in a `dictation` event: `level` while it records (the first one: the mic is open), `transcript` with `partial` (the live words) and
//! `final`, and otherwise how it ended: the notice `nothing` (`no_sound`, `quiet`, `no_words`), or an error (`no_input`,
//! `stt_down` before anything was said, `stt_lost` for a recording that no service took). The notice `ended` says that it
//! stopped by itself (`longest`, `mic`), and `hearing` why nothing is heard while it goes on (`no_sound`, `quiet`, `ok`).

use crate::clients::{self, ClientError, Stt, reachable};
use crate::dsp::RATE;
use crate::live;
use crate::protocol::{Event, Open};
use crate::rig::session::speech_to_text;
use crate::rig::{Msg, emit};
use crate::route;
use crate::transcribe::retry_wait;
use crate::wav;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// The `mode` of an `open` that dictates.
pub(crate) const MODE: &str = "dictation";
/// The longest recording: five minutes, as in Agent Hub.
const LONGEST: usize = 5 * 60 * RATE as usize;
/// The quietest a voice at arm's length gets, in dB; a quiet room is about -80.
const AUDIBLE_DB: f32 = -66.0;
/// A frame this loud counts as speech.
const VOICED_DB: f32 = -50.0;
/// Kept from before the first sound, so that its beginning is not cut off.
const LEAD: usize = RATE as usize / 2;
/// Nothing but zeros for this long from the start: the mic is switched off.
const NO_SOUND: Duration = Duration::from_secs(1);
/// The same after there was sound: some mics clean the pause between two sentences to zeros.
const NO_MORE_SOUND: Duration = Duration::from_secs(3);
/// The mic works, but nobody is heard.
const QUIET: Duration = Duration::from_secs(3);
/// How long the mic may take to send its first frame (a USB or Bluetooth mic wakes up).
const FIRST_FRAME: Duration = Duration::from_secs(3);
/// No frame for this long in the middle: the mic is gone. A mic whose tool ends is told at once; a busy machine may hold
/// frames back for a second or two, and that is no reason to end what the user is saying.
const STALL: Duration = Duration::from_secs(3);
/// Recorded on after the key went up: the end of the last word.
const TAIL: Duration = Duration::from_millis(200);
/// How often the live words are asked for, in samples (1.5 s).
const LIVE_EVERY: usize = RATE as usize * 3 / 2;
/// The live words are asked for the part after the last piece that was at least this long (18 s).
const PIECE: usize = 18 * RATE as usize;
/// The frames between two levels: about ten a second.
const LEVEL_EVERY: u32 = 3;
/// The longest wait for the text after the key went up.
const GIVE_UP: Duration = Duration::from_secs(75);
/// Said on purpose, "Thank you" takes longer than this.
const INVENTED_BELOW_MS: u64 = 300;
/// Whole transcripts a recogniser writes for silence or noise (lower case, no punctuation).
const STOCK: [&str; 12] = [
    "thank you",
    "thanks",
    "thanks for watching",
    "thank you for watching",
    "you",
    "bye",
    "obrigado",
    "obrigada",
    "tchau",
    "legendas pela comunidade amaraorg",
    "legendas pela comunidade das amaraorg",
    "subtitles by the amaraorg community",
];

/// What a request answered.
#[derive(Debug)]
pub(crate) enum Answer {
    /// The service does not accept connections (asked at the start).
    Down(ClientError),
    /// The live words of the samples up to `to`.
    Live {
        to: usize,
        result: Result<String, ClientError>,
    },
    /// The whole recording.
    Final(Result<String, ClientError>),
}

/// Where a recording is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Recording,
    /// The key is up: the mic closes at this time.
    Closing(Instant),
    /// The recording is with the speech service, until this time at the latest.
    Waiting(Instant),
    /// The outcome was said.
    Over,
}

/// One dictation.
#[derive(Debug)]
pub(crate) struct Dictation {
    /// Tells the answers to this recording from those to one thrown away.
    id: u64,
    stt: Option<Arc<Stt>>,
    tx: Sender<Msg>,
    mic: Option<live::Tool>,
    phase: Phase,
    opened: Instant,
    last_frame: Option<Instant>,
    last_sound: Instant,
    ever_sound: bool,
    loudest: f32,
    voiced: usize,
    pcm: Vec<i16>,
    /// The samples recorded, those before the first sound too.
    recorded: usize,
    frames: u32,
    /// The loudest frame since the last level.
    peak: f32,
    /// Why nothing is heard, as it was last said.
    hearing: &'static str,
    /// The words of the pieces the live words are done with, and where the next piece starts.
    settled: String,
    settled_to: usize,
    live_due: usize,
    live_asked: bool,
    /// The live words are asked for until a request fails: they are a preview.
    live_on: bool,
    wav: Arc<Vec<u8>>,
    refused: u32,
}

impl Dictation {
    /// Opens the mic and asks whether the speech service is there. `None` when the mic cannot be opened (said).
    pub(crate) fn open(open: &Open, tx: Sender<Msg>, id: u64, now: Instant) -> Option<Self> {
        let mic = if let Some(clip) = open.mic_file.as_deref() {
            crate::rig::mic::spawn(PathBuf::from(clip), tx.clone());
            None
        } else {
            match live::capture(source(open.device_in.as_deref()).as_deref(), tx.clone()) {
                Ok(tool) => Some(tool),
                Err(detail) => {
                    say(Event::Error {
                        kind: "no_input".into(),
                        detail,
                    });
                    return None;
                }
            }
        };
        let mut dictation = Self::on_open_mic(open, tx, id, now);
        dictation.mic = mic;
        Some(dictation)
    }

    /// Records from the frames of a mic that somebody else has open.
    pub(crate) fn on_open_mic(open: &Open, tx: Sender<Msg>, id: u64, now: Instant) -> Self {
        let dictation = Self::new(speech_to_text(open), tx, id, now);
        dictation.ask_whether_it_is_there(open);
        dictation
    }

    fn new(stt: Option<Arc<Stt>>, tx: Sender<Msg>, id: u64, now: Instant) -> Self {
        Self {
            id,
            stt,
            tx,
            mic: None,
            phase: Phase::Recording,
            opened: now,
            last_frame: None,
            last_sound: now,
            ever_sound: false,
            loudest: f32::NEG_INFINITY,
            voiced: 0,
            pcm: Vec::new(),
            recorded: 0,
            frames: 0,
            peak: f32::NEG_INFINITY,
            hearing: "ok",
            settled: String::new(),
            settled_to: 0,
            live_due: LIVE_EVERY,
            live_asked: false,
            live_on: true,
            wav: Arc::default(),
            refused: 0,
        }
    }

    /// A service that is down is said now, not after what the user has to say. One of the two answering is enough.
    fn ask_whether_it_is_there(&self, open: &Open) {
        let urls: Vec<String> = [&open.stt_url, &open.stt_fallback_url]
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        let (tx, id) = (self.tx.clone(), self.id);
        std::thread::spawn(move || {
            let answers = urls
                .iter()
                .map(|url| clients::Endpoint::parse(url).and_then(|endpoint| reachable(&endpoint)));
            let there = answers.reduce(Result::or);
            if let Err(error) = there.unwrap_or(Err(ClientError::Url)) {
                let _ = tx.send(Msg::Dictated(id, Answer::Down(error)));
            }
        });
    }

    /// One frame of the mic.
    pub(crate) fn frame(&mut self, frame: &[i16], now: Instant) {
        if !self.records() {
            return;
        }
        self.last_frame = Some(now);
        self.recorded += frame.len();
        let (db, sound) = loudness(frame);
        if sound {
            self.last_sound = now;
            self.ever_sound = true;
        }
        self.loudest = self.loudest.max(db);
        self.voiced += if (VOICED_DB..).contains(&db) { frame.len() } else { 0 };
        self.pcm.extend_from_slice(frame);
        if !self.audible() {
            let extra = self.pcm.len().saturating_sub(LEAD);
            self.pcm.drain(..extra);
        }
        self.say_level(db);
        self.say_hearing(now);
        if self.phase == Phase::Recording {
            self.ask_live();
            if self.recorded >= LONGEST {
                self.end_by_itself("longest", now);
            }
        }
    }

    fn say_level(&mut self, db: f32) {
        self.peak = self.peak.max(db);
        if self.frames.is_multiple_of(LEVEL_EVERY) {
            say(Event::Level {
                level: meter(self.peak),
                ms: ms_of(self.recorded),
            });
            self.peak = f32::NEG_INFINITY;
        }
        self.frames += 1;
    }

    /// Says at once that nothing is heard, and takes it back as soon as something is.
    fn say_hearing(&mut self, now: Instant) {
        let hearing = self.why_nothing(now).unwrap_or("ok");
        if hearing != self.hearing {
            self.hearing = hearing;
            notice("hearing", hearing);
        }
    }

    fn why_nothing(&self, now: Instant) -> Option<&'static str> {
        let limit = if self.ever_sound { NO_MORE_SOUND } else { NO_SOUND };
        if now.saturating_duration_since(self.last_sound) >= limit {
            Some("no_sound")
        } else if !self.audible() && now.saturating_duration_since(self.opened) >= QUIET {
            Some("quiet")
        } else {
            None
        }
    }

    fn audible(&self) -> bool {
        self.loudest >= AUDIBLE_DB
    }

    /// The live words, when they are due and the service has answered the request before: a slow service is asked less.
    fn ask_live(&mut self) {
        // Before anything is audible only the last half second is kept, which is never enough.
        let due = (self.live_due..).contains(&self.pcm.len());
        if !self.live_on || self.live_asked || !due {
            return;
        }
        let Some(stt) = self.stt.clone() else { return };
        let to = self.pcm.len();
        self.live_due = to + LIVE_EVERY;
        self.live_asked = true;
        let wav = wav::encode_mono16(self.pcm.get(self.settled_to..).unwrap_or_default(), RATE);
        self.ask(move || Answer::Live {
            to,
            result: clients::transcribe(&stt, &wav),
        });
    }

    /// The key went up: a little more is recorded, then the recording is written down.
    pub(crate) fn finish(&mut self, now: Instant) {
        if self.phase == Phase::Recording {
            self.phase = Phase::Closing(now + TAIL);
        }
    }

    /// The mic stopped: what was said until then is written down.
    pub(crate) fn mic_gone(&mut self, now: Instant) {
        match self.phase {
            Phase::Recording if self.last_frame.is_none() => self.fail("no_input", "the microphone sent nothing"),
            Phase::Recording => self.end_by_itself("mic", now),
            Phase::Closing(_) => self.write_down(now),
            Phase::Waiting(_) | Phase::Over => {}
        }
    }

    fn end_by_itself(&mut self, why: &str, now: Instant) {
        notice("ended", why);
        self.write_down(now);
    }

    /// The clock: the mic that stopped sending, the end of the tail, the text that does not come.
    pub(crate) fn tick(&mut self, now: Instant) {
        match self.phase {
            Phase::Recording => {
                let (since, limit) = self.last_frame.map_or((self.opened, FIRST_FRAME), |last| (last, STALL));
                if now.saturating_duration_since(since) > limit {
                    self.mic_gone(now);
                }
            }
            Phase::Closing(at) if now >= at => self.write_down(now),
            Phase::Waiting(until) if now >= until => self.fail("stt_lost", "the service did not answer in time"),
            Phase::Closing(_) | Phase::Waiting(_) | Phase::Over => {}
        }
    }

    /// The mic is closed, and the recording goes to the speech service when there is something to hear in it.
    fn write_down(&mut self, now: Instant) {
        self.close_mic();
        if !self.audible() {
            let why = self.why_nothing(now).unwrap_or("quiet");
            self.phase = Phase::Over;
            notice("nothing", why);
            return;
        }
        self.phase = Phase::Waiting(now + GIVE_UP);
        self.wav = Arc::new(wav::encode_mono16(&self.pcm, RATE));
        self.ask_final(Duration::ZERO);
    }

    fn ask_final(&self, wait: Duration) {
        let Some(stt) = self.stt.clone() else { return };
        let wav = Arc::clone(&self.wav);
        self.ask(move || {
            std::thread::sleep(wait);
            Answer::Final(clients::transcribe(&stt, &wav))
        });
    }

    fn ask(&self, work: impl FnOnce() -> Answer + Send + 'static) {
        let (tx, id) = (self.tx.clone(), self.id);
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Dictated(id, work()));
        });
    }

    /// Whether it still takes the mic's frames.
    pub(crate) fn records(&self) -> bool {
        matches!(self.phase, Phase::Recording | Phase::Closing(_))
    }

    /// A request of the recording `id` answered.
    pub(crate) fn answered(&mut self, id: u64, answer: Answer, now: Instant) {
        if id != self.id {
            return;
        }
        match answer {
            Answer::Down(error) => {
                if self.phase == Phase::Recording {
                    self.fail("stt_down", &error.to_string());
                }
            }
            Answer::Live { to, result } => self.live_words(to, result),
            Answer::Final(result) => self.final_words(result, now),
        }
    }

    fn live_words(&mut self, to: usize, result: Result<String, ClientError>) {
        self.live_asked = false;
        let Ok(text) = result else {
            self.live_on = false;
            return;
        };
        let text = joined(&self.settled, &text);
        // Also after the key went up: they are what is left when the service then fails.
        if self.phase != Phase::Over && has_words(&text) {
            say(Event::Transcript {
                kind: "partial".into(),
                text: clients::corrected(self.stt.as_deref(), text.clone()).0,
                voiced_ms: None,
                alone_ms: None,
                faint: false,
                heard: Vec::new(),
            });
        }
        if to - self.settled_to >= PIECE {
            self.settled = text;
            self.settled_to = to;
        }
    }

    fn final_words(&mut self, result: Result<String, ClientError>, now: Instant) {
        let Phase::Waiting(until) = self.phase else { return };
        match result {
            Ok(text) => {
                self.phase = Phase::Over;
                let text = joined("", &text);
                if invented(&text, ms_of(self.voiced)) {
                    notice("nothing", "no_words");
                    return;
                }
                let (text, heard) = clients::corrected(self.stt.as_deref(), text);
                say(Event::Transcript {
                    kind: "final".into(),
                    text,
                    voiced_ms: Some(ms_of(self.voiced)),
                    alone_ms: None,
                    faint: false,
                    heard,
                });
            }
            Err(error) => {
                self.refused += 1;
                let wait = retry_wait(self.refused);
                let later = error.fails_over() || matches!(error, ClientError::Status(408 | 429));
                if !later || now + wait >= until {
                    self.fail("stt_lost", &error.to_string());
                    return;
                }
                if self.refused == 1 {
                    notice("stt_waits", &error.to_string());
                }
                self.ask_final(wait);
            }
        }
    }

    fn fail(&mut self, kind: &str, detail: &str) {
        self.close_mic();
        self.phase = Phase::Over;
        say(Event::Error {
            kind: kind.into(),
            detail: detail.into(),
        });
    }

    fn close_mic(&mut self) {
        if let Some(mic) = self.mic.take() {
            mic.stop();
        }
    }

    /// The helper ends, or the user threw the recording away.
    pub(crate) fn close(mut self) {
        self.close_mic();
    }
}

/// The mic the settings name while it is there, else the system's default.
fn source(named: Option<&str>) -> Option<String> {
    let named = named?;
    let there = route::snapshot().is_none_or(|s| s.sources.is_empty() || s.sources.iter().any(|name| name == named));
    there.then(|| named.to_owned())
}

fn say(event: Event) {
    emit(&Event::Dictation { event: Box::new(event) });
}

fn notice(kind: &str, detail: &str) {
    say(Event::Notice {
        kind: kind.into(),
        detail: detail.into(),
    });
}

fn ms_of(samples: usize) -> u64 {
    samples as u64 * 1000 / u64::from(RATE)
}

/// The loudness of a frame in dB (0 is the loudest possible, -100 nothing), and whether there is any sound in it. A
/// mic that is switched off gives zeros, some with a last bit that flickers.
fn loudness(frame: &[i16]) -> (f32, bool) {
    let energy: f32 = frame.iter().map(|s| (f32::from(*s) / 32_768.0).powi(2)).sum();
    #[expect(clippy::cast_precision_loss, reason = "a frame has 512 samples")]
    let mean = energy / frame.len().max(1) as f32;
    let sound = frame.iter().any(|s| s.unsigned_abs() > 1);
    (20.0 * mean.sqrt().max(1e-5).log10(), sound)
}

/// The meter's height, 0 to 100, over the range in which people speak to a mic.
fn meter(db: f32) -> u8 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 0..=100 just before"
    )]
    let level = ((db + 65.0) / 45.0 * 100.0).clamp(0.0, 100.0) as u8;
    level
}

/// Two pieces of text as one line: the segments of a recogniser come with line breaks.
fn joined(before: &str, text: &str) -> String {
    before
        .split_whitespace()
        .chain(text.split_whitespace())
        .collect::<Vec<_>>()
        .join(" ")
}

fn has_words(text: &str) -> bool {
    without_sounds(text).chars().any(char::is_alphanumeric)
}

/// The text without `[Music]`, `*coughs*` and `♪`: what a recogniser writes for a sound.
fn without_sounds(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(['[', '*']) {
        let (before, tail) = rest.split_at(at);
        out.push_str(before);
        let close = if tail.starts_with('[') { ']' } else { '*' };
        if let Some((_, after)) = tail.get(1..).and_then(|inner| inner.split_once(close)) {
            rest = after;
        } else {
            out.push_str(tail);
            rest = "";
        }
        out.push(' ');
    }
    out.push_str(rest);
    out
}

/// Whether the recogniser made the text up: no words, or a stock phrase with next to no speech behind it.
fn invented(text: &str, voiced_ms: u64) -> bool {
    let plain: String = without_sounds(text)
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect();
    let plain = joined("", &plain);
    plain.is_empty() || (voiced_ms < INVENTED_BELOW_MS && STOCK.contains(&plain.as_str()))
}

#[cfg(test)]
mod tests;
