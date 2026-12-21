//! One rig session (one `open`): the timeline of samples, the null sink with its keep-alive, the simulated echo, the
//! canceller and the segmenter. Everything runs on the timeline the mic clock sets; the events it emits are in ms from
//! `open`.

use super::{Msg, emit};
use crate::canceller::{Canceller, SoftNlms};
use crate::capture::{FrontEnd, LATENCY};
use crate::clients::Endpoint;
use crate::dsp::{FRAME, db, resample_tts_to_capture, s16_le_to_f32, samples_of_ms, tone};
use crate::echo_path::EchoPath;
use crate::gen_queue::PlayQueue;
use crate::mode::{self, Mode, Platform};
use crate::protocol::{Command, Event, Open};
use crate::silero::{self, Detector};
use crate::transcribe::{Done, Turn};
use crate::vad::{Decision, Segmenter, ms_of};
use std::path::PathBuf;
use std::sync::mpsc::Sender;

/// The generation id that is not a generation: a stop or a play of it is refused with an error (review finding 7). The
/// probe's tone is not a generation at all: it has a lane of its own in the queue.
const RESERVED_GEN: u64 = u64::MAX;
/// The ERLE pass mark of the probe, in dB (design 5.3).
const PASS_DB: f64 = 20.0;
/// The sink the rig uses when `open` names none.
const DEFAULT_SINK: &str = "voice_rig_sink";
/// Amplitude of the probe tone (0..1 of full scale).
const TONE_AMP: f32 = 0.3;
/// Frequency of the probe tone.
const TONE_HZ: f64 = 1000.0;
/// The seed of the simulated room.
const ROOM_SEED: u64 = 0x00c0_ffee;

/// The null sink: running, or suspended (the spike's failure, F2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sink {
    Running,
    Suspended,
}

/// The canceller's state (`ready.aec`, F9): missing until a probe has run; ok when the last probe reached the pass mark;
/// failed when the last probe did not. Only a probe changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Aec {
    Missing,
    Ok,
    Failed,
}

impl Aec {
    fn word(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Ok => "ok",
            Self::Failed => "failed",
        }
    }
}

/// The switches of the TUI: the half-duplex gate, the mute, and the push-to-talk key.
#[derive(Debug, Clone, Copy, Default)]
struct Switches {
    gate: bool,
    mute: bool,
    ptt: bool,
}

/// The ERLE measure of a probe: the sink state found when it was asked, the tone's length, the tone's start on the
/// timeline (the first sample the sink takes, which is behind any sentence queued ahead of the probe), and the energy
/// sums over the window of the tone.
#[derive(Debug, Clone, Copy)]
struct Probe {
    found: &'static str,
    len: u64,
    tone_start: Option<u64>,
    sum_mic: f64,
    sum_out: f64,
}

/// One open helper in rig mode.
#[derive(Debug)]
pub(crate) struct Session {
    sink_name: String,
    linked: bool,
    /// The listening mode in use: push to talk unless `apply_mode` offers open mic (SHOULD 3).
    ptt_mode: bool,
    /// The mode `open` asked for: open mic (the default) or push to talk.
    requested: Mode,
    sink: Sink,
    queue: PlayQueue,
    pcm_dir: Option<PathBuf>,
    /// What reached the null sink, in memory (the tests read it; nothing is written to disk).
    #[cfg(test)]
    recorded: Vec<f32>,
    echo: EchoPath,
    canceller: SoftNlms,
    segmenter: Segmenter,
    /// The capture front end (VM-10): the high-pass and the suppressor, before voice detection.
    front: FrontEnd,
    /// The voice detector (Silero v5, VM-11); None when the model does not load (a fault is reported at open).
    detector: Option<Detector>,
    /// The speech-to-text side: utterance audio, partials, finals, the vocabulary check (VM-15, VM-20 to VM-22).
    turn: Turn,
    switches: Switches,
    mic_live: bool,
    timeline: u64,
    probe: Option<Probe>,
    aec: Aec,
}

impl Session {
    /// Opens the rig for `open`: starts the mic clock (when a clip is named) and emits `ready`.
    pub(crate) fn open(open: &Open, tx: Sender<Msg>) -> Self {
        let endpoint = open.stt_url.as_deref().and_then(|url| Endpoint::parse(url).ok());
        let mut session = Self {
            sink_name: open.sink.clone().unwrap_or_else(|| DEFAULT_SINK.into()),
            linked: open.reference_map.as_deref().unwrap_or("aux") == "aux",
            // Push to talk until `apply_mode` has checked the canceller state (SHOULD 3).
            ptt_mode: true,
            requested: if open.mode == "push_to_talk" {
                Mode::PushToTalk
            } else {
                Mode::OpenMic
            },
            sink: if open.rig_suspend_sink == Some(true) {
                Sink::Suspended
            } else {
                Sink::Running
            },
            queue: PlayQueue::new(),
            pcm_dir: open.rig_pcm_dir.as_deref().map(PathBuf::from),
            #[cfg(test)]
            recorded: Vec::new(),
            echo: EchoPath::new(echo_gain_db(), room_seed()),
            canceller: SoftNlms::new(),
            segmenter: Segmenter::new(open.silence_ms),
            front: FrontEnd::new(),
            detector: None,
            turn: Turn::new(endpoint, tx.clone()),
            switches: Switches::default(),
            mic_live: false,
            timeline: 0,
            probe: None,
            aec: Aec::Missing,
        };
        match Detector::new() {
            Ok(detector) => session.detector = Some(detector),
            Err(detail) => emit(&Event::Error {
                kind: "vad_unavailable".into(),
                detail,
            }),
        }
        session.turn.start_vocab_check();
        session.apply_mode();
        match open.mic_file.as_deref() {
            Some(path) => {
                super::mic::spawn(PathBuf::from(path), tx);
                session.mic_live = true;
            }
            None => emit(&Event::Error {
                kind: "rig_mic_missing".into(),
                detail: "rig mode needs mic_file".into(),
            }),
        }
        // The keep-alive starts the sink at open: a sink that opened SUSPENDED is running before any probe (F2).
        session.keep_alive();
        session.report_ready();
        session
    }

    /// The `ready` event: the canceller state and the reference state. Sent after open and after each probe.
    fn report_ready(&self) {
        emit(&Event::Ready {
            aec: self.aec.word().into(),
            reference_state: self.sink_state().into(),
        });
    }

    /// Whether a clip is open and has not failed (the stall watchdog watches it).
    pub(crate) fn mic_live(&self) -> bool {
        self.mic_live
    }

    /// The clip cannot be read any more: the watchdog stops.
    pub(crate) fn mic_fault(&mut self) {
        self.mic_live = false;
    }

    /// The source stalled: an open utterance is closed at the stall (its voiced audio so far), not at the end of the source.
    pub(crate) fn source_stalled(&mut self) {
        if let Some(decision) = self.segmenter.close(self.timeline) {
            self.decided(decision, self.timeline);
        }
    }

    /// Runs one command of an open session (open and close are the helper's).
    pub(crate) fn command(&mut self, command: Command) {
        match command {
            Command::Play { generation, .. } | Command::Stop { generation } if generation == RESERVED_GEN => {
                reserved_generation();
            }
            Command::Probe { tone_ms } => self.start_probe(tone_ms),
            Command::Play { generation, pcm_ref } => self.play(generation, &pcm_ref),
            Command::Stop { generation } => self.stop(generation),
            Command::Gate { on } => self.switches.gate = on,
            Command::Ptt { down } => self.switches.ptt = down,
            Command::Mute { on } => self.switches.mute = on,
            Command::RigSuspend => self.suspend(),
            Command::Open(_) | Command::Close => {}
        }
    }

    /// One capture frame: the sink's next samples, the echo they make at the mic, the canceller, the probe and the
    /// segmenter. `near` is the clip's frame (silence once the clip has ended).
    pub(crate) fn frame(&mut self, near: &[i16]) {
        let base = self.timeline;
        let taken = self.queue.take(FRAME);
        let reference = taken.samples;
        #[cfg(test)]
        self.recorded.extend_from_slice(&reference);
        report_done(&taken.done, base + FRAME as u64);
        self.mark_tone_start(base, taken.probe_at);
        let echo = self.echo.process(&reference);
        let mic: Vec<f32> = near
            .iter()
            .zip(&echo)
            .map(|(n, e)| f32::from(*n) / 32768.0 + e)
            .collect();
        // The canceller gets the reference only when it is linked (F1): an unlinked reference is silent to it.
        let canc_ref = if self.linked { reference } else { vec![0.0; FRAME] };
        let out = self.canceller.process(&mic, &canc_ref);
        self.measure_probe(base, &mic, &out);
        // The front end runs on the canceller's residual; its output is delayed by LATENCY, so its frame starts there.
        let fe = self.front.process(&out);
        let start = base.saturating_sub(LATENCY as u64);
        let forwarded = !self.switches.gate && !self.switches.mute && (!self.ptt_mode || self.switches.ptt);
        let voiced = forwarded && self.detect(&fe);
        if !self.turn.is_down() {
            self.turn.push(&fe, start, voiced);
            if let Some(decision) = self.segmenter.push(start, voiced) {
                self.decided(decision, start + FRAME as u64);
            }
        }
        self.timeline = base + FRAME as u64;
        self.finish_probe();
    }

    /// The voice flag of one front-end frame (VM-11). A detector fault is reported once and the frame counts as silence.
    fn detect(&mut self, frame: &[f32]) -> bool {
        let Some(detector) = self.detector.as_mut() else {
            return false;
        };
        match detector.probability(frame) {
            Ok(prob) => prob >= silero::THRESHOLD,
            Err(detail) => {
                self.detector = None;
                emit(&Event::Error {
                    kind: "vad_failed".into(),
                    detail,
                });
                false
            }
        }
    }

    /// A segmenter decision: the speech event, and the utterance's audio goes to the speech-to-text side. `now` is the end
    /// of the front-end frame the decision was made on (the clock a start's pre-roll is cut from).
    fn decided(&mut self, decision: Decision, now: u64) {
        report_decision(decision);
        match decision {
            Decision::Start { onset } => self.turn.start(onset, now),
            Decision::End { voiced_ms, .. } => self.turn.end(voiced_ms),
        }
    }

    /// A speech-to-text answer from its thread: its events go out in order; a refusal stops capture.
    pub(crate) fn stt_done(&mut self, done: Done) {
        for event in self.turn.done(done) {
            emit(&event);
        }
        if self.turn.is_down() {
            self.segmenter.reset();
        }
    }

    /// The sink is lost in the middle of playback (the device-lost race): the queue is dropped, each generation reports
    /// `device_lost`, and the sink stays suspended until a play or a probe starts it again.
    fn suspend(&mut self) {
        self.sink = Sink::Suspended;
        let dropped = self.queue.drop_all();
        for generation in &dropped.generations {
            self.report_played(*generation, "device_lost");
        }
        if !dropped.generations.is_empty() {
            emit(&Event::Device {
                event: "lost".into(),
                name: self.sink_name.clone(),
            });
        }
        // A probe whose tone never reached the sink cannot be measured: it fails now, with the sink as it is.
        if dropped.probe && self.probe.is_some_and(|p| p.tone_start.is_none()) {
            self.probe = None;
            self.conclude(0.0, self.sink_state());
        }
    }

    /// The keep-alive: a suspended sink is started again before anything plays on it.
    fn keep_alive(&mut self) {
        self.sink = Sink::Running;
    }

    fn sink_state(&self) -> &'static str {
        match self.sink {
            Sink::Running => "running",
            Sink::Suspended => "suspended",
        }
    }

    /// Queues the probe's tone behind the sentences already queued. Its window starts on the tone itself, once the sink
    /// takes the first sample of the tone (see `mark_tone_start`).
    fn start_probe(&mut self, tone_ms: u32) {
        // One probe at a time: a second one would overwrite the first one's window and lose its result (review finding 3).
        if self.probe.is_some() {
            emit(&Event::Error {
                kind: "probe_busy".into(),
                detail: "a probe is in flight; ask again when its probe_result has come".into(),
            });
            return;
        }
        let found = self.sink_state();
        self.keep_alive();
        let len = samples_of_ms(tone_ms.clamp(100, 10_000));
        let len_samples = usize::try_from(len).unwrap_or(FRAME);
        self.queue.enqueue_probe(tone(len_samples, TONE_HZ, TONE_AMP));
        self.probe = Some(Probe {
            found,
            len,
            tone_start: None,
            sum_mic: 0.0,
            sum_out: 0.0,
        });
    }

    /// The tone starts where the sink takes its first sample: `probe_at` is the offset of that sample in this frame.
    fn mark_tone_start(&mut self, base: u64, probe_at: Option<usize>) {
        let (Some(at), Some(probe)) = (probe_at, self.probe.as_mut()) else {
            return;
        };
        if probe.tone_start.is_none() {
            probe.tone_start = Some(base + at as u64);
        }
    }

    fn play(&mut self, generation: u64, pcm_ref: &str) {
        let Some(path) = self.sentence_path(pcm_ref) else {
            emit(&Event::Error {
                kind: "pcm_ref".into(),
                detail: "no sentence of that name in the rig folder".into(),
            });
            return;
        };
        let Ok(bytes) = std::fs::read(&path) else {
            emit(&Event::Error {
                kind: "pcm_missing".into(),
                detail: "the sentence file cannot be read".into(),
            });
            return;
        };
        self.keep_alive();
        // A refused late sentence (its generation was stopped) is dropped here (F15); nothing is reported for it.
        self.queue
            .enqueue(generation, resample_tts_to_capture(&s16_le_to_f32(&bytes)));
    }

    /// The file of a sentence: a plain name in the rig folder, never a path.
    fn sentence_path(&self, pcm_ref: &str) -> Option<PathBuf> {
        if pcm_ref.is_empty() || pcm_ref.contains(['/', '\\', ':']) || pcm_ref.starts_with('.') {
            return None;
        }
        self.pcm_dir.as_ref().map(|dir| dir.join(format!("{pcm_ref}.pcm")))
    }

    fn stop(&mut self, generation: u64) {
        if self.queue.stop(generation) {
            self.report_played(generation, "stopped");
        }
    }

    /// Sums the probe's energy over the window of its tone: 40 to 90 percent of the tone, after the canceller has converged.
    fn measure_probe(&mut self, base: u64, mic: &[f32], out: &[f32]) {
        let Some(probe) = self.probe.as_mut() else {
            return;
        };
        let Some(start) = probe.tone_start else {
            return;
        };
        let win_lo = start + probe.len * 4 / 10;
        let win_hi = start + probe.len * 9 / 10;
        for (i, (m, o)) in mic.iter().zip(out).enumerate() {
            let t = base + i as u64;
            if t >= win_lo && t < win_hi {
                probe.sum_mic += f64::from(*m) * f64::from(*m);
                probe.sum_out += f64::from(*o) * f64::from(*o);
            }
        }
    }

    /// Emits the probe's ERLE once its tone has played out (the tone's own length, from where it started).
    fn finish_probe(&mut self) {
        let Some(probe) = self.probe else {
            return;
        };
        let Some(start) = probe.tone_start else {
            return;
        };
        if self.timeline < start + probe.len {
            return;
        }
        self.probe = None;
        let erle = if probe.sum_mic > 0.0 {
            db(probe.sum_mic / probe.sum_out.max(1e-18))
        } else {
            0.0
        };
        self.conclude(erle.min(99.0), probe.found);
    }

    /// The result of a probe: its ERLE, the sink state it found, the canceller state it sets, and `ready` after it.
    fn conclude(&mut self, erle: f64, found: &'static str) {
        self.aec = if erle >= PASS_DB { Aec::Ok } else { Aec::Failed };
        emit(&Event::ProbeResult {
            erle_db: erle,
            reference_state: found.into(),
        });
        self.apply_mode();
        self.report_ready();
    }

    /// The listening mode, derived from the request and the canceller state (VM-07, VM-154, VM-180, F9; SHOULD 3): open mic
    /// only when the request asks for it and `mode::select` offers it on the current `aec`. Otherwise push to talk, and
    /// when the request asked for open mic, the strip's line goes out as a `notice` of kind `push_to_talk`. Run at open
    /// and after each probe.
    fn apply_mode(&mut self) {
        let platform = if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Linux
        };
        let offer = mode::select(platform, self.aec.word(), self.aec == Aec::Ok);
        self.ptt_mode = !(self.requested == Mode::OpenMic && offer.mode == Mode::OpenMic);
        if self.ptt_mode
            && self.requested == Mode::OpenMic
            && let Some(line) = offer.notice
        {
            emit(&Event::Notice {
                kind: "push_to_talk".into(),
                detail: line,
            });
        }
    }

    fn report_played(&self, generation: u64, reason: &str) {
        emit(&Event::Played {
            generation,
            t_ms: ms_of(self.timeline),
            reason: reason.into(),
        });
    }

    /// Ends the session: the sink's remaining sentences report `stopped`.
    pub(crate) fn close(self) {
        let remaining = self.queue.drop_all().generations;
        for generation in &remaining {
            self.report_played(*generation, "stopped");
        }
    }

    /// A session for the unit tests whose clip is open (the stall watchdog watches it): no events until a test drives a
    /// frame.
    #[cfg(test)]
    pub(crate) fn for_test_live() -> Self {
        let mut session = Self::for_test();
        session.mic_live = true;
        session
    }

    /// The sink's timeline in samples (the tests check that a stall invents no frame).
    #[cfg(test)]
    pub(crate) fn timeline(&self) -> u64 {
        self.timeline
    }

    /// A session for the unit tests: no mic clip, no events until a test drives a frame.
    #[cfg(test)]
    fn for_test() -> Self {
        Self {
            sink_name: DEFAULT_SINK.into(),
            linked: true,
            ptt_mode: true,
            requested: Mode::OpenMic,
            sink: Sink::Running,
            queue: PlayQueue::new(),
            pcm_dir: None,
            recorded: Vec::new(),
            echo: EchoPath::new(0.0, ROOM_SEED),
            canceller: SoftNlms::new(),
            segmenter: Segmenter::new(1000),
            front: FrontEnd::new(),
            detector: None,
            turn: Turn::new(None, std::sync::mpsc::channel().0),
            switches: Switches::default(),
            mic_live: false,
            timeline: 0,
            probe: None,
            aec: Aec::Missing,
        }
    }
}

/// The `done` events of the generations that ended within a frame ending at `at`.
fn report_done(done: &[u64], at: u64) {
    for generation in done {
        emit(&Event::Played {
            generation: *generation,
            t_ms: ms_of(at),
            reason: "done".into(),
        });
    }
}

/// A play or a stop of `RESERVED_GEN`: it is not a generation, so it is refused and changes nothing.
fn reserved_generation() {
    emit(&Event::Error {
        kind: "reserved_generation".into(),
        detail: "generation u64::MAX is not a generation; it is refused".into(),
    });
}

/// The speech event of a segmenter decision.
fn report_decision(decision: Decision) {
    match decision {
        Decision::Start { onset } => emit(&Event::SpeechStart { t_ms: ms_of(onset) }),
        Decision::End {
            at,
            voiced_ms,
            audio_ms,
        } => emit(&Event::SpeechEnd {
            t_ms: ms_of(at),
            voiced_ms,
            audio_ms,
        }),
    }
}

/// The seed of the simulated room's tail and noise: `SPIDAIR_RIG_ROOM_SEED` (the measurement starts each canceller with a
/// new room), or the fixed seed when unset.
fn room_seed() -> u64 {
    std::env::var("SPIDAIR_RIG_ROOM_SEED")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(ROOM_SEED)
}

/// The echo gain of the room, from `SPIDAIR_RIG_ECHO_GAIN_DB` (the measurement sweeps it); 0 dB when unset.
fn echo_gain_db() -> f64 {
    std::env::var("SPIDAIR_RIG_ECHO_GAIN_DB")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.0)
        .clamp(-20.0, 20.0)
}

#[cfg(test)]
mod tests {
    use super::{Aec, FRAME, Session};

    /// SHOULD 3 (review): the listening mode follows the canceller. Open mic needs `ok`; missing and failed are push to talk.
    #[test]
    fn open_mic_follows_the_canceller_state() {
        let mut session = Session::for_test();
        session.apply_mode();
        assert!(session.ptt_mode, "no probe has run: push to talk");
        session.aec = Aec::Ok;
        session.apply_mode();
        assert!(!session.ptt_mode, "a passing probe: open mic");
        session.aec = Aec::Failed;
        session.apply_mode();
        assert!(session.ptt_mode, "a failing probe: push to talk again");
    }

    /// The sink's samples are kept in memory for the tests: what reached the sink, in order, and silence after it.
    #[test]
    fn sink_capture_keeps_what_reached_the_sink_in_memory() {
        let mut session = Session::for_test();
        assert!(
            session.queue.enqueue(1, vec![0.5; 2 * FRAME]),
            "a sentence of an open generation is queued"
        );
        for _ in 0..3 {
            session.frame(&[0; FRAME]);
        }
        assert_eq!(
            session.recorded.len(),
            3 * FRAME,
            "one frame of the sink per capture frame"
        );
        let (sentence, rest) = session.recorded.split_at(2 * FRAME);
        assert!(
            sentence.iter().all(|s| *s > 0.49),
            "the sentence reached the sink (0.5 of full scale)"
        );
        assert!(
            rest.iter().all(|s| *s == 0.0),
            "the sink is silent once the sentence ends"
        );
    }
}

#[cfg(test)]
mod path_tests {
    use super::Session;
    use std::path::{Path, PathBuf};

    /// NOTE 6 (review): a sentence name is a plain name in the rig folder. A `:` is refused too: on Windows `C:x` has a
    /// drive prefix, which escapes the folder (`join` replaces the folder with the prefix).
    #[test]
    fn sentence_path_refuses_names_that_leave_the_rig_folder() {
        let mut session = Session::for_test();
        session.pcm_dir = Some(PathBuf::from("rig"));
        for name in ["", "../x", "a/b", "a\\b", ".hidden", "C:x", "C:\\x", "x:y"] {
            assert_eq!(session.sentence_path(name), None, "{name:?} is refused");
        }
        assert_eq!(
            session.sentence_path("greeting").as_deref(),
            Some(Path::new("rig/greeting.pcm")),
            "a plain name is found in the rig folder"
        );
    }
}
