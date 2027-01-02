//! One rig session (one `open`): the timeline of samples, the null sink with its keep-alive, the simulated echo, the
//! canceller and the segmenter. Everything runs on the timeline the mic clock sets; the events it emits are in ms from
//! `open`.

use super::recover::{AGAIN, Recovery, Step};
use super::{Msg, emit};
use crate::canceller::{Canceller, SoftNlms};
use crate::capture::{FrontEnd, LATENCY};
use crate::clients::{Endpoint, Stt, synthesize_timed, tts_event};
use crate::dsp::{FRAME, db, resample_tts_to_capture, s16_le_to_f32, samples_of_ms, tone};
use crate::ear::Ear;
use crate::echo_path::EchoPath;
use crate::endpoint::{answer_sent_to_stt, sent_to_stt};
use crate::gate::HalfDuplex;
use crate::gen_queue::PlayQueue;
use crate::his_voice::HisVoice;
use crate::live;
use crate::mode::{self, Mode, Platform};
use crate::phrases;
use crate::protocol::{Command, Event, Open};
use crate::rig::Synth;
use crate::route;
use crate::silero::{self, Detector};
use crate::speak_queue::{Audio, Next, Request, SpeakQueue, WARM_UP};
use crate::transcribe::{Done, Turn, asleep, is_loud};
use crate::vad::{Decision, Segmenter, ms_of};
use spidair_voice::AecState;
use spidair_voice::barge::{Action, Barge};
use spidair_voice::tts::{NOT_SPOKEN, SAMPLE_RATE, duration_ok_at};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// How long after a device event the route is looked at again: a change comes as several events.
/// Every sentence is synthesised at this speed; the playback queue applies the user's.
const SYNTH_SPEED: f64 = 1.0;
const DEVICES_SETTLE: Duration = Duration::from_millis(300);
/// A playback tool that fails again this soon after it was reopened is a fault to report, not a device that went.
const OUTPUT_RETRY: Duration = Duration::from_secs(5);
/// The sound of a reply on speakers, in samples, that a canceller just loaded gets before the mic is opened over it (8 s).
/// Until then it leaves enough of the reply to be taken for a voice: in a simulated room, 16 of 16 runs heard the reply as the
/// mic opened after 1.5 s, and 12 of 16 after 4 s (2026-12-28). It is once for each time voice or the output is switched on,
/// not for each reply.
const CONVERGE: u64 = 128_000;
/// An utterance that starts this long after a reply, in samples (10 s), may be a one-word answer to it.
const ANSWER_WITHIN: u64 = 160_000;
/// A speech service that was asked nothing for this long takes seconds for its next sentence.
const TTS_COLD: Duration = Duration::from_secs(60);
/// How long the room sounds after the last sample of a reply, in samples (300 ms).
const ROOM_TAIL: u64 = 4_800;
/// The generation id that is not a generation: a stop or a play of it is refused with an error (review finding 7). The
/// probe's tone is not a generation at all: it has a lane of its own in the queue.
const RESERVED_GEN: u64 = u64::MAX;
/// The frames dropped after a mute or a released talk key: the front end's output is a frame behind the mic, and the
/// noise suppressor overlaps into the next one.
const SHUT_FRAMES: u8 = 2;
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
/// The keep-alive writes silence to the reference sink once a second of capture (VM-58): a suspended sink is woken by it.
const KEEP_ALIVE_SAMPLES: u64 = 16_000;
/// The detail of the `half_duplex` notice: the mic is closed while a reply plays, and barge-in is off.
const HALF_DUPLEX_DETAIL: &str =
    "Echo canceller not active: the mic is closed while a reply plays, and barge-in is off";
/// The detail of the `notice` that says barge-in is off after a failed probe (VM-53; the TUI shows the full message).
const BARGE_OFF_DETAIL: &str = "echo reference not active";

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
    /// The room noise in the same window (the clip's own frames: in the rig the near end is known). The ERLE is the echo's
    /// power over the residual echo's, so the noise floor is taken out of both sums: without it a quiet room (VM-10,
    /// -45 dBFS) capped the measure at about 19 dB and the probe disarmed barge-in with a working canceller (F6).
    sum_near: f64,
}

/// The state of the live session's device tools.
#[derive(Debug, Default)]
struct Repair {
    /// The devices follow `pactl`'s events (there was a `pactl` when voice turned on).
    following: bool,
    /// A tool stopped: the devices are reopened even if the route is the same.
    stale: bool,
    last_output_fault: Option<Instant>,
    /// No playback tool works: sentences are reported as not played, until the devices are opened again.
    no_speaker: bool,
    /// The mic stopped and is being opened again.
    mic: Recovery,
}

/// One open helper in rig mode.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent session flags, not a state machine"
)]
pub(crate) struct Session {
    /// Where the session's messages go: the reader threads of the mic, the speech requests and the speech services.
    tx: Sender<Msg>,
    /// The speech service of `speak` (`voice.ttsUrl`); None when `open` named none.
    tts: Option<Endpoint>,
    /// The live session: the samples go to the device and the mic is the real one (no simulated room or echo).
    live: bool,
    /// The output device of the live session (None when no playback tool started).
    output: Option<live::Output>,
    /// The capture tool of the live session, stopped when the session closes.
    capture: Option<live::Tool>,
    /// What is recorded beside it: what the speakers play, and the mic before the echo canceller.
    beside: Vec<live::Tool>,
    /// The devices the settings name (`None` is the system default).
    named_input: Option<String>,
    named_output: Option<String>,
    /// Where the live session plays and listens now (`None` without `pactl`).
    route: Option<route::Route>,
    /// The echo canceller loaded for speakers.
    canceller_module: Option<route::Canceller>,
    /// `pactl subscribe`, which tells the session when to look at the route again, and when to.
    watch: Option<live::Tool>,
    devices_due: Option<Instant>,
    /// The devices' tools that stopped, and what is done about it.
    repair: Repair,
    /// The frames still dropped after the user closed the mic.
    shut: u8,
    /// `voice.bargeIn`.
    barge_allowed: bool,
    /// `voice.bargeInWithoutCanceller`: an output that does not say what it is, and for which no canceller can be loaded,
    /// counts as headphones.
    unknown_is_headphones: bool,
    /// `voice.ignoreOtherAudio`: what other programs play is taken out of the mic too.
    ignores_others: bool,
    /// Samples of reply a canceller just loaded still gets with the mic closed.
    converging: u64,
    /// The user spoke over the reply: the playback waits until it is known whether it was meant.
    held: bool,
    /// Until when the room sounds of the reply.
    sounds_until: u64,
    /// The last frame a reply played in.
    replied: Option<u64>,
    /// Where the engine's own phrases are kept, and the speech service's name for them.
    phrase_dir: Option<PathBuf>,
    tts_name: String,
    /// The voice asked for last, to wake the speech service with, and when it was asked.
    tts_voice: Option<(String, f64)>,
    tts_asked: Option<Instant>,
    /// The half-duplex gate as last reported (a `gate` notice goes out when it changes).
    gate_closed: bool,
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
    /// Whether the open utterance is still the user's own voice.
    his: HisVoice,
    /// The onset of an utterance begun by somebody who went on after him: its start is told when a window is him.
    unannounced: Option<u64>,
    /// The capture front end (VM-10): the high-pass and the suppressor, before voice detection.
    front: FrontEnd,
    /// The voice detector (Silero v5, VM-11); None when the model does not load (a fault is reported at open).
    detector: Option<Detector>,
    /// Whether the user speaks over the music of another program.
    ear: Ear,
    /// The speech-to-text side: utterance audio, partials, finals, the vocabulary check (VM-15, VM-20 to VM-22).
    turn: Turn,
    switches: Switches,
    mic_live: bool,
    timeline: u64,
    probe: Option<Probe>,
    aec: Aec,
    /// The barge-in rule (VM-50 to VM-54): armed by a passing probe (or by `headphones`), fed the voice of each frame
    /// during playback.
    barge: Barge,
    /// Headphones: no half duplex, and barge-in is armed without a canceller.
    headphones: bool,
    /// The half-duplex gate (VM-55): closed while speech plays with a canceller that is not healthy.
    half: HalfDuplex,
    /// The generation whose speech is audible now, as the barge rule and the gate were told.
    playing_gen: Option<u64>,
    /// Test only: the energy of the canceller's output so far.
    #[cfg(test)]
    out_energy: f32,
    /// Test only: whether the last frame counted as the user's voice.
    #[cfg(test)]
    last_voiced: bool,
    /// The sentences waiting for the speech service (one request at a time, so they stay in order) and kept phrases.
    speech: SpeakQueue,
    word_ends: std::collections::HashMap<u64, Vec<u64>>,
    /// The audio length queued per generation, reported with its `speaking` event.
    audio_ms: std::collections::HashMap<u64, u64>,
    /// The keep-alive tick of the last frame (one per `KEEP_ALIVE_SAMPLES`).
    keep_alive_tick: u64,
}

/// The speech-to-text service `open` names, with its fallback.
pub(crate) fn speech_to_text(open: &Open) -> Option<Arc<Stt>> {
    let main = open.stt_url.as_deref().and_then(|url| Endpoint::parse(url).ok())?;
    let fallback = open
        .stt_fallback_url
        .as_deref()
        .and_then(|url| Endpoint::parse(url).ok());
    Some(Arc::new(Stt::new(main, open.stt_model.clone(), fallback)))
}

impl Session {
    /// Opens the rig for `open`: starts the mic clock (when a clip is named) and emits `ready`.
    pub(crate) fn open(open: &Open, tx: Sender<Msg>) -> Self {
        // In the rig the setting says what the output is; a live session looks at the device (`apply_route`).
        let setting = open.barge_in_without_canceller == Some(true);
        let headphones = setting && open.mic_file.is_some();
        let stt = speech_to_text(open);
        let mut session = Self {
            tx: tx.clone(),
            tts: open.tts_url.as_deref().and_then(|url| Endpoint::parse(url).ok()),
            live: open.mic_file.is_none(),
            output: None,
            capture: None,
            beside: Vec::new(),
            named_input: open.device_in.clone(),
            named_output: open.device_out.clone(),
            route: None,
            canceller_module: None,
            watch: None,
            devices_due: None,
            repair: Repair::default(),
            shut: 0,
            barge_allowed: open.barge_in.unwrap_or(true),
            unknown_is_headphones: setting,
            ignores_others: open.ignore_other_audio.unwrap_or(true),
            converging: 0,
            held: false,
            sounds_until: 0,
            replied: None,
            phrase_dir: open.phrase_dir.as_deref().map(PathBuf::from),
            tts_name: open.tts_url.clone().unwrap_or_default(),
            tts_voice: None,
            tts_asked: None,
            gate_closed: false,
            sink_name: open.sink.clone().unwrap_or_else(|| DEFAULT_SINK.into()),
            linked: open.reference_map.as_deref().unwrap_or("aux") == "aux",
            // `apply_mode` says the same with its notice; it is not run while the named output is gone.
            ptt_mode: open.mode == "push_to_talk",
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
            his: HisVoice::default(),
            unannounced: None,
            front: FrontEnd::new(),
            detector: None,
            ear: Ear::default(),
            turn: Turn::new(stt, tx.clone()),
            switches: Switches::default(),
            mic_live: false,
            timeline: 0,
            probe: None,
            aec: Aec::Missing,
            barge: Barge::new(open.barge_in.unwrap_or(true)).without_canceller(headphones),
            headphones,
            half: HalfDuplex::new(),
            playing_gen: None,
            #[cfg(test)]
            out_energy: 0.0,
            #[cfg(test)]
            last_voiced: false,
            audio_ms: std::collections::HashMap::new(),
            speech: SpeakQueue::default(),
            word_ends: std::collections::HashMap::new(),
            keep_alive_tick: 0,
        };
        session.start(open, tx);
        session
    }

    /// The detector, the start-up checks and the devices (or the rig's clip) of a new session.
    fn start(&mut self, open: &Open, tx: Sender<Msg>) {
        self.barge.voice_on(0);
        match Detector::new() {
            Ok(detector) => {
                self.ear = Ear::new(&detector);
                self.detector = Some(detector);
            }
            Err(detail) => emit(&Event::Error {
                kind: "vad_unavailable".into(),
                detail,
            }),
        }
        self.turn.start_vocab_check();
        match open.mic_file.as_deref() {
            Some(path) => {
                self.apply_mode();
                super::mic::spawn(PathBuf::from(path), tx);
                self.mic_live = true;
            }
            None => self.open_live(),
        }
        // The keep-alive starts the sink at open: a sink that opened SUSPENDED is running before any probe (F2).
        self.keep_alive();
        self.report_ready();
    }

    /// The settings changed while voice is on: takes over the services, the silence, the barge-in and the devices of `open`.
    /// What is queued and playing goes on.
    pub(crate) fn configure(&mut self, open: &Open, now: Instant) {
        self.turn.set_service(speech_to_text(open));
        self.tts = open.tts_url.as_deref().and_then(|url| Endpoint::parse(url).ok());
        self.tts_name = open.tts_url.clone().unwrap_or_default();
        self.segmenter.set_silence(open.silence_ms);
        self.barge_allowed = open.barge_in.unwrap_or(true);
        let setting = open.barge_in_without_canceller == Some(true);
        let ignores_others = open.ignore_other_audio.unwrap_or(true);
        let moved = (&self.named_input, &self.named_output) != (&open.device_in, &open.device_out)
            || (self.unknown_is_headphones, self.ignores_others) != (setting, ignores_others);
        self.unknown_is_headphones = setting;
        self.ignores_others = ignores_others;
        self.named_input.clone_from(&open.device_in);
        self.named_output.clone_from(&open.device_out);
        if self.live && moved {
            self.reopen(now);
        } else {
            self.arm_barge();
        }
    }

    /// The live session's devices. With `pactl` the route follows the output device (see [`route`]); without it the
    /// devices are used as the settings name them.
    fn open_live(&mut self) {
        route::unload_stale();
        if route::snapshot().is_some() {
            self.repair.following = true;
            let now = Instant::now();
            if !self.reroute(now) {
                self.repair.mic.mic_lost(now);
            }
            return;
        }
        let (input, output) = (self.named_input.clone(), self.named_output.clone());
        self.open_capture(input.as_deref());
        self.open_output(output.as_deref());
        self.apply_mode();
    }

    /// Capture from `device`. A device that cannot start is an `error` (`no_input`) and the other side still runs.
    fn open_capture(&mut self, device: Option<&str>) {
        match live::capture(device, self.tx.clone()) {
            Ok(tool) => {
                self.capture = Some(tool);
                self.mic_live = true;
            }
            Err(detail) => {
                self.mic_live = false;
                emit(&Event::Error {
                    kind: "no_input".into(),
                    detail,
                });
            }
        }
    }

    /// Playback to `device`, pinned there when the settings name the output. A device that cannot start is an `error`
    /// (`no_output`: no speech) and capture still runs.
    fn open_output(&mut self, device: Option<&str>) {
        match live::Output::open(device, self.named_output.is_some(), self.tx.clone()) {
            Ok(output) => {
                self.output = Some(output);
                self.repair.no_speaker = false;
            }
            Err(detail) => {
                self.give_up_output();
                emit(&Event::Error {
                    kind: "no_output".into(),
                    detail,
                });
            }
        }
    }

    /// Nothing plays any more: the queued sentences are reported as not played, so nobody waits for their end.
    fn give_up_output(&mut self) {
        self.repair.no_speaker = true;
        for generation in self.queue.drop_all().generations {
            self.report_played(generation, "no_output");
        }
    }

    /// A device event came: the route is looked at again shortly (a change comes as several events).
    pub(crate) fn devices_changed(&mut self, now: Instant) {
        // Until it is known what plays now, the mic is not trusted to be out of its hearing (see `trusted`).
        self.devices_due.get_or_insert(now + DEVICES_SETTLE);
    }

    /// The device events ended: the sound server went away. The route is looked at until it answers again.
    pub(crate) fn watch_ended(&mut self, now: Instant) {
        self.watch = None;
        self.devices_due.get_or_insert(now + AGAIN);
    }

    /// The playback tool stopped by itself. With a followed route this is most often the device going: the route is
    /// looked at again, else the tool is started again. Only a second stop soon after is reported (`no_output`).
    pub(crate) fn output_fault(&mut self, detail: String, now: Instant) -> Option<Event> {
        self.output = None;
        let again = self
            .repair
            .last_output_fault
            .replace(now)
            .is_some_and(|last| now.saturating_duration_since(last) < OUTPUT_RETRY);
        self.repair.stale = true;
        if !again {
            if self.repair.following {
                self.devices_changed(now);
            } else {
                let output = self.named_output.clone();
                self.open_output(output.as_deref());
            }
            return None;
        }
        self.give_up_output();
        Some(Event::Error {
            kind: "no_output".into(),
            detail,
        })
    }

    /// Looks at the route again when an event asked for it, and opens the devices again when the mic stopped. True when
    /// the devices were reopened.
    pub(crate) fn follow_devices(&mut self, now: Instant) -> bool {
        match self.repair.mic.step(now) {
            Step::Wait => {}
            Step::Reopen => return self.reopen(now),
            Step::GiveUp => emit(&Event::Error {
                kind: "no_input".into(),
                detail: "the microphone did not come back".into(),
            }),
        }
        if self.devices_due.is_none_or(|due| now < due) {
            return false;
        }
        self.devices_due = None;
        self.reroute(now)
    }

    /// Opens the devices again after the mic stopped.
    fn reopen(&mut self, now: Instant) -> bool {
        self.repair.stale = true;
        if self.repair.following {
            return self.reroute(now);
        }
        self.close_devices();
        let (input, output) = (self.named_input.clone(), self.named_output.clone());
        self.open_capture(input.as_deref());
        self.open_output(output.as_deref());
        true
    }

    /// Opens the devices the route now asks for, when it changed: the echo canceller for speakers, none for headphones,
    /// no output while a named device is gone (the speech waits in the queue). True when anything was reopened.
    fn reroute(&mut self, now: Instant) -> bool {
        let Some(snapshot) = route::snapshot() else {
            // The sound server restarts: it is asked again.
            self.devices_due = Some(now + AGAIN);
            return false;
        };
        if self.watch.is_none() {
            self.watch = live::watch(self.tx.clone());
        }
        let next = route::resolve(
            &snapshot,
            self.named_output.as_deref(),
            self.named_input.as_deref(),
            self.route.as_ref(),
        );
        if self.route.as_ref() == Some(&next) && !self.repair.stale {
            return false;
        }
        self.repair.stale = false;
        self.repair.no_speaker = false;
        let was_lost = self.route.as_ref().is_some_and(|r| r.sink.is_none());
        self.close_devices();
        let cancelled = next.source.as_deref().and_then(|source| self.cancel(&next, source));
        let source = cancelled
            .as_ref()
            .map(|c| c.source.clone())
            .or_else(|| next.source.clone());
        let sink = cancelled
            .as_ref()
            .and_then(|c| c.sink.clone())
            .or_else(|| next.sink.clone());
        self.open_capture(source.as_deref());
        if let Some(heard) = next.reference(true).filter(|_| self.ignores_others) {
            let room = live::listen(heard, self.tx.clone());
            let plain = next.source.as_deref().filter(|_| cancelled.is_some());
            let plain = plain.map(|source| live::beside(source, self.tx.clone()));
            self.beside
                .extend(room.ok().into_iter().chain(plain.and_then(Result::ok)));
        }
        if let Some(sink) = sink.as_deref() {
            self.open_output(Some(sink));
        }
        if next.sink.is_none() {
            emit(&Event::Device {
                event: "output_lost".into(),
                name: next.label.clone(),
            });
        } else {
            if was_lost {
                emit(&Event::Device {
                    event: "output_restored".into(),
                    name: next.label.clone(),
                });
            }
            emit(&Event::Notice {
                kind: "output".into(),
                detail: format!(
                    "{}: {}, echo canceller {}",
                    next.label,
                    format!("{:?}", next.kind).to_ascii_lowercase(),
                    if cancelled.is_some() { "on" } else { "off" }
                ),
                utt: None,
            });
        }
        // After the output's own notice: this one may say that the mic is closed while a reply plays.
        self.apply_route(&next, cancelled.is_some());
        self.canceller_module = cancelled;
        self.route = Some(next);
        true
    }

    /// The echo canceller for `next`, whose mic is `source`: for all the speakers play, or for the reply alone.
    fn cancel(&self, next: &route::Route, source: &str) -> Option<route::Canceller> {
        let all = next
            .reference(true)
            .filter(|_| self.ignores_others)
            .and_then(|sink| route::Canceller::load(source, sink));
        all.or_else(|| route::Canceller::load_for_reply(source, next.reference(false)?))
    }

    /// The canceller and barge-in state for a new route.
    fn apply_route(&mut self, next: &route::Route, cancelled: bool) {
        self.headphones = next.is_out_of_hearing(!cancelled && self.unknown_is_headphones);
        self.aec = if cancelled { Aec::Ok } else { Aec::Missing };
        self.converging = if cancelled && !self.headphones { CONVERGE } else { 0 };
        self.arm_barge();
        if next.sink.is_some() {
            self.apply_mode();
            self.report_ready();
        }
    }

    /// The barge-in rule for the settings and the canceller as they are now.
    fn arm_barge(&mut self) {
        let now = ms_of(self.timeline);
        self.barge = Barge::new(self.barge_allowed).without_canceller(self.headphones);
        self.barge.voice_on(now);
        if self.aec == Aec::Ok {
            let _ = self.barge.probe_result(AecState::Ok, now);
        }
        if let Some(generation) = self.playing_gen {
            self.barge.playback_started(generation);
        }
    }

    /// The mic heard the reply: neither the echo canceller nor the headphones are trusted until the output changes.
    fn distrust_canceller(&mut self) {
        if self.aec != Aec::Ok && !self.headphones {
            return;
        }
        self.aec = Aec::Failed;
        self.headphones = false;
        self.arm_barge();
        if self
            .barge
            .probe_result(AecState::Failed, ms_of(self.timeline))
            .is_some()
        {
            emit(&Event::Notice {
                kind: "barge_off".into(),
                detail: BARGE_OFF_DETAIL.into(),
                utt: None,
            });
        }
        self.apply_mode();
    }

    /// Stops capture and playback, then unloads the canceller.
    fn close_devices(&mut self) {
        for tool in self.capture.take().into_iter().chain(self.beside.drain(..)) {
            tool.stop();
        }
        if let Some(output) = self.output.take() {
            output.tool().stop();
        }
        self.canceller_module = None;
    }

    /// Whether the speech waits: the named output is gone, or the playback tool stopped and is about to be opened again.
    fn output_lost(&self) -> bool {
        self.route.as_ref().is_some_and(|r| r.sink.is_none())
            || (self.repair.following && self.output.is_none() && !self.repair.no_speaker)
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

    /// The clip cannot be read any more, or the capture tool stopped: the watchdog stops. The event to report, if any.
    pub(crate) fn mic_fault(&mut self, detail: String, now: Instant) -> Option<Event> {
        self.mic_live = false;
        if self.live {
            return self.mic_lost(detail, now);
        }
        self.close_utterance();
        Some(Event::Error {
            kind: "mic_file".into(),
            detail,
        })
    }

    /// The mic sends nothing more: what the user was saying goes to recognition as far as it was heard, and a live
    /// session opens its devices again. The event to report, once for a fault and its failed repairs.
    pub(crate) fn mic_lost(&mut self, detail: String, now: Instant) -> Option<Event> {
        self.close_utterance();
        let news = !self.live || self.repair.mic.mic_lost(now);
        news.then(|| Event::Error {
            kind: "source_stalled".into(),
            detail,
        })
    }

    /// An open utterance is closed here (its voiced audio so far), not at the end of the source.
    fn close_utterance(&mut self) {
        if let Some(decision) = self.segmenter.close(self.timeline) {
            self.decided(decision, self.timeline);
        }
    }

    /// Runs one command of an open session (open and close are the helper's).
    pub(crate) fn command(&mut self, command: Command) {
        match command {
            Command::Play { generation, .. } | Command::Speak { generation, .. } | Command::Stop { generation }
                if generation == RESERVED_GEN =>
            {
                reserved_generation();
            }
            Command::Speak {
                generation,
                text,
                voice,
                speed,
                ahead,
            } => {
                self.queue.set_speed(speed);
                self.speak(Request {
                    generation: Some(generation),
                    text,
                    voice,
                    speed: SYNTH_SPEED,
                    ahead,
                });
            }
            Command::Tempo { speed } => self.queue.set_speed(speed),
            Command::Probe { tone_ms } => self.start_probe(tone_ms),
            Command::Play { generation, pcm_ref } => self.play(generation, &pcm_ref),
            Command::Stop { generation } => self.stop(generation),
            Command::Hold { on } => self.hold(on),
            Command::Gate { on } => self.switches.gate = on,
            Command::Prepare { texts, voice, .. } => self.prepare(texts, &voice, SYNTH_SPEED),
            Command::DistrustCanceller => self.distrust_canceller(),
            Command::Ptt { down } => self.switches.ptt = down,
            Command::Mute { on } => self.switches.mute = on,
            Command::RigSuspend => {
                // The rig's way to a panic with the devices open (tests/rig/orphans.rs).
                assert!(
                    std::env::var_os("SPIDAIR_RIG_PANIC").is_none(),
                    "the rig asked for a panic"
                );
                self.suspend();
            }
            // The helper's own.
            Command::Open(_) | Command::Configure(_) | Command::Dictate { .. } | Command::Discard | Command::Close => {}
        }
    }

    /// One capture frame: the sink's next samples, the echo they make at the mic, the canceller, the probe and the
    /// segmenter. `near` is the clip's frame (silence once the clip has ended).
    #[expect(
        clippy::too_many_lines,
        reason = "one step of the audio path; the test hook adds four lines"
    )]
    pub(crate) fn frame(&mut self, near: &[i16]) {
        let base = self.timeline;
        if self.repair.mic.heard() {
            emit(&Event::Notice {
                kind: "mic_back".into(),
                detail: "the microphone sends audio again".into(),
                utt: None,
            });
        }
        self.keep_alive_tick(base);
        // With the named output gone, or the playback held, nothing is taken: the speech goes on where it was afterwards.
        let held = self.held && self.playing_gen.is_some();
        let taken = if held || self.output_lost() {
            crate::gen_queue::Taken::silence(FRAME)
        } else {
            self.queue.take(FRAME)
        };
        if !held {
            self.track_playback(taken.speaking, base);
        }
        if self.playing_gen.is_some() {
            self.replied = Some(base);
        }
        let taken_speaks = taken.speaking.is_some();
        let reference = taken.samples;
        if let Some(output) = &self.output {
            output.write(&reference);
        }
        #[cfg(test)]
        self.recorded.extend_from_slice(&reference);
        report_done(&taken.done, base + FRAME as u64);
        self.mark_tone_start(base, taken.probe_at);
        // The live session's echo is the room's, not a simulation: nothing is added here, and no near-end is known.
        let echo = if self.live {
            vec![0.0; FRAME]
        } else {
            self.echo.process(&reference)
        };
        let mic: Vec<f32> = near
            .iter()
            .zip(&echo)
            .map(|(n, e)| f32::from(*n) / 32768.0 + e)
            .collect();
        // The canceller gets the reference only when it is linked (F1): an unlinked reference is silent to it. The live
        // session's echo is cancelled by the server (or there is none), so its mic is left as it is.
        let canc_ref = if self.linked && !self.headphones && !self.live {
            reference
        } else {
            vec![0.0; FRAME]
        };
        let out = self.canceller.process(&mic, &canc_ref);
        #[cfg(test)]
        {
            self.out_energy += out.iter().map(|v| v * v).sum::<f32>();
        }
        let near_f: Vec<f32> = if self.live {
            vec![0.0; near.len()]
        } else {
            near.iter().map(|n| f32::from(*n) / 32768.0).collect()
        };
        self.measure_probe(base, &mic, &out, &near_f);
        // The front end runs on the canceller's residual; its output is delayed by LATENCY, so its frame starts there.
        let fe = self.front.process(&out);
        let start = base.saturating_sub(LATENCY as u64);
        let gated = self.half.closed(ms_of(base), self.trusted());
        if taken_speaks {
            self.sounds_until = base + FRAME as u64 + ROOM_TAIL;
            self.converging = self.converging.saturating_sub(FRAME as u64);
        }
        if gated != self.gate_closed {
            self.gate_closed = gated;
            emit(&Event::Notice {
                kind: "gate".into(),
                detail: if gated { "closed (reply)".into() } else { "open".into() },
                utt: None,
            });
        }
        let shut = self.shut();
        let forwarded = !gated && !shut;
        // Over a reply the mic before the canceller hears the reply.
        let over_music = start >= self.sounds_until && self.ear.hears();
        let voiced = forwarded && (self.detect(&fe) || over_music);
        #[cfg(test)]
        {
            self.last_voiced = voiced;
        }
        // Whoever goes on after his turn does not interrupt the reply.
        self.barge_frame(start, voiced && !self.his.others());
        self.hear(&fe, start, forwarded, voiced);
        self.timeline = base + FRAME as u64;
        self.finish_probe();
    }

    /// What the speakers play. The reply is in it too: what sounds of that is told from the user's words by its own rules.
    pub(crate) fn room_frame(&mut self, frame: &[i16]) {
        if self.timeline < self.sounds_until {
            self.turn.push_room(&vec![0; frame.len()]);
        } else {
            self.turn.push_room(frame);
            self.ear.played(frame, is_loud(frame));
        }
    }

    /// The mic before the canceller. What the user said while it was closed is kept nowhere.
    pub(crate) fn plain_frame(&mut self, frame: &[i16]) {
        if self.shut == 0 && !self.gate_closed {
            self.turn.push_plain(frame);
            self.ear.mic(frame);
        } else {
            self.ear.close();
        }
    }

    /// Test only: what was recorded beside the utterance opened last, the played sound and the plain mic.
    #[cfg(test)]
    pub(crate) fn beside_for_test(&self) -> (Vec<i16>, Vec<i16>) {
        let (room, plain) = self.turn.beside();
        (room.to_vec(), plain.to_vec())
    }

    /// Test only: an utterance is open from now on.
    #[cfg(test)]
    pub(crate) fn start_for_test(&mut self) {
        self.turn.start(0, 0);
    }

    /// Test only: whether the last frame counted as the user's voice.
    #[cfg(test)]
    pub(crate) fn was_voiced(&self) -> bool {
        self.last_voiced
    }

    /// Whether the mic may be open over a reply: it does not hear the output, or the canceller takes the output away.
    fn trusted(&self) -> bool {
        // Headphones that are being pulled out are speakers by now: the reply plays on, and nobody has looked yet.
        self.aec == Aec::Ok && self.converging == 0 || self.headphones && self.devices_due.is_none()
    }

    /// The playback waits (`on`), or goes on from where it was: then what interrupted it was not the user, who may still
    /// do so.
    fn hold(&mut self, on: bool) {
        if self.held
            && !on
            && let Some(generation) = self.playing_gen
        {
            self.barge.playback_resumed(generation);
        }
        self.held = on;
    }

    /// Whether the user closed the mic for the audio the front end gives now: muted, gated, or the talk key up.
    fn shut(&mut self) -> bool {
        let closed = self.switches.gate || self.switches.mute || (self.ptt_mode && !self.switches.ptt);
        let shut = closed || self.shut > 0;
        self.shut = if closed {
            SHUT_FRAMES
        } else {
            self.shut.saturating_sub(1)
        };
        shut
    }

    /// One front-end frame for recognition. A frame that is not `forwarded` is not kept anywhere: neither in the open
    /// utterance, which it closes, nor in the audio kept from before a start.
    fn hear(&mut self, fe: &[f32], start: u64, forwarded: bool, voiced: bool) {
        if !self.turn.listens() {
            self.segmenter.reset();
            self.turn.forget();
            return;
        }
        if forwarded {
            // Headphones are out of the mic's hearing: nothing said over them is an echo.
            let alone = start >= self.sounds_until || self.headphones;
            self.turn.push(fe, start, voiced, alone);
        } else {
            self.turn.forget();
            self.his.forget();
        }
        if let Some(decision) = self.segment(start, forwarded, voiced) {
            if matches!(decision, Decision::End { .. }) {
                self.his.fell_quiet();
            }
            self.decided(decision, start + FRAME as u64);
        }
        if forwarded {
            self.listen_for_him(fe, voiced, start + FRAME as u64);
        }
        self.listen_ahead(start + FRAME as u64);
    }

    /// While an utterance is open, asks whether its last window is the user. Not with push to talk: the key says when.
    fn listen_for_him(&mut self, fe: &[f32], voiced: bool, now: u64) {
        let utt = self.turn.open_utt().filter(|_| !self.ptt_mode);
        self.his.push(&crate::transcribe::pcm(fe), voiced, utt.is_some());
        let Some(utt) = utt else { return };
        if let Some(window) = self.his.due(utt, now)
            && !self.turn.ask_speaker(utt, now, &window)
        {
            self.his.not_asked();
        }
    }

    /// A verdict on a window: he is heard, or he is done while somebody goes on.
    pub(crate) fn speaker(&mut self, utt: u64, at: u64, him: Option<bool>) {
        let open = self.turn.open_utt();
        if self.his.verdict(utt, at, him, open, self.segmenter.silence()) {
            if let Some(decision) = self.segmenter.close(self.timeline) {
                self.decided(decision, self.timeline);
            }
        } else if him == Some(true) && open == Some(utt) {
            self.announce();
        }
    }

    /// Tells the start of an utterance that was held back.
    fn announce(&mut self) {
        if let Some(onset) = self.unannounced.take() {
            report_decision(Decision::Start { onset }, self.turn.open_utt());
            self.wake_speech(Instant::now());
        }
    }

    /// In a pause the words so far are recognised, and how they sound says how long the pause may last.
    fn listen_ahead(&mut self, now: u64) {
        match self.segmenter.paused(now) {
            Some(voiced_ms) if sent_to_stt(voiced_ms) || self.answers(now) && answer_sent_to_stt(voiced_ms) => {
                self.turn.pause();
            }
            Some(_) => {}
            None => self.turn.go_on(),
        }
        self.segmenter.sounds(self.turn.over());
    }

    /// Whether an utterance now may be an answer to a reply.
    fn answers(&self, now: u64) -> bool {
        self.replied.is_some_and(|at| now.saturating_sub(at) < ANSWER_WITHIN)
    }

    /// The segmenter's step for one frame that starts at `start`. A frame that is not forwarded (gate, mute, push to talk
    /// up) never reaches the segmenter as unvoiced: an open utterance is closed at its start, as a stalled source closes it.
    fn segment(&mut self, start: u64, forwarded: bool, voiced: bool) -> Option<Decision> {
        if forwarded {
            self.segmenter.push(start, voiced)
        } else {
            self.segmenter.close(start)
        }
    }

    /// The keep-alive: at each tick of the capture clock the reference sink is written with silence, so a suspended sink is
    /// running again (VM-58, F2).
    fn keep_alive_tick(&mut self, base: u64) {
        let tick = base / KEEP_ALIVE_SAMPLES;
        if tick != self.keep_alive_tick {
            self.keep_alive_tick = tick;
            self.keep_alive();
        }
    }

    /// The playback of a generation starts and ends for the barge rule and the gate (VM-51, VM-55).
    fn track_playback(&mut self, speaking: Option<u64>, base: u64) {
        self.half.frame(ms_of(base), speaking.is_some());
        match speaking {
            Some(generation) if self.playing_gen != Some(generation) => {
                self.playing_gen = Some(generation);
                self.barge.playback_started(generation);
                emit(&Event::Speaking {
                    generation,
                    t_ms: ms_of(base),
                    audio_ms: self.audio_ms.remove(&generation),
                    word_ends_ms: self.word_ends.remove(&generation),
                });
            }
            Some(_) => {}
            None => {
                if self.playing_gen.take().is_some() {
                    self.barge.playback_stopped();
                }
            }
        }
    }

    /// One frame of voice in the barge rule: 250 ms of it during playback confirms a barge-in (VM-51). The echo matcher
    /// needs words, which the audio path does not have: the matcher runs on the transcript (VM-56, `spidair_voice::echo`).
    fn barge_frame(&mut self, start: u64, voiced: bool) {
        if let Some(Action::Confirm { onset_ms, .. }) = self.barge.frame(ms_of(start), voiced, false) {
            emit(&Event::BargeConfirm {
                t_ms: ms_of(start + FRAME as u64),
                onset_ms,
                echo_mode: "aec".into(),
            });
        }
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
        match decision {
            Decision::Start { onset } => {
                let utt = self.turn.start(onset, now);
                if self.his.others() {
                    self.unannounced = Some(onset);
                } else {
                    self.unannounced = None;
                    report_decision(decision, Some(utt));
                    self.wake_speech(Instant::now());
                }
            }
            Decision::End { voiced_ms, .. } => {
                // One held back is told whole: the transcription side says whether he was in it.
                self.announce();
                // The end names the utterance the turn has open: the one its start opened.
                report_decision(decision, self.turn.open_utt());
                for event in self.turn.end(voiced_ms, self.answers(now)) {
                    emit(&event);
                }
            }
        }
    }

    /// A speech service that was idle is woken while the user still speaks, so that the answer does not wait for it.
    fn wake_speech(&mut self, now: Instant) {
        let cold = asleep(self.tts_asked, now, TTS_COLD);
        let Some((voice, speed)) = self.tts_voice.clone().filter(|_| cold && self.speech.is_idle()) else {
            return;
        };
        self.speech.push(Request {
            generation: None,
            text: WARM_UP.to_owned(),
            voice,
            speed,
            ahead: false,
        });
        self.synthesise();
    }

    /// A speech-to-text answer from its thread: its events go out in order.
    pub(crate) fn stt_done(&mut self, done: Done) {
        for event in self.turn.done(done) {
            emit(&event);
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
            sum_near: 0.0,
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

    /// `speak`: the sentence joins the synthesis queue; its PCM comes back as `Msg::Synth`, and the main loop queues it
    /// for playback. Without a speech service the request is refused with a `tts_down` error. Every sentence gets its
    /// `played`, also one that cannot be played: the host waits for it.
    fn speak(&mut self, request: Request) {
        let Some(generation) = request.generation else { return };
        if self.tts.is_none() {
            emit(&Event::Error {
                kind: "tts_down".into(),
                detail: "no speech service: voice.ttsUrl is not set".into(),
            });
            self.report_played(generation, "failed");
            return;
        }
        if self.repair.no_speaker {
            self.report_played(generation, "no_output");
            return;
        }
        self.tts_voice = Some((request.voice.clone(), request.speed));
        self.speech.push(request);
        self.synthesise();
    }

    /// `prepare`: the phrases are rendered when nothing else waits, and kept, also for the next start.
    fn prepare(&mut self, texts: Vec<String>, voice: &str, speed: f64) {
        if self.tts.is_none() {
            return;
        }
        self.tts_voice = Some((voice.to_owned(), speed));
        self.speech.sounds(voice, speed);
        for text in texts {
            let request = Request {
                generation: None,
                text,
                voice: voice.to_owned(),
                speed,
                ahead: false,
            };
            let kept = self
                .phrase_dir
                .as_deref()
                .and_then(|dir| phrases::load(dir, &self.tts_name, &request));
            match kept {
                Some(audio) => {
                    self.speech.keep(&request, audio);
                    phrase_ready(&request);
                }
                None => self.speech.push(request),
            }
        }
        self.synthesise();
    }

    /// Takes the queue's next steps: kept phrases play at once; one request to the speech service runs on a thread.
    fn synthesise(&mut self) {
        while let Some(next) = self.speech.next() {
            match next {
                Next::Play(generation, audio) => self.queue_audio(generation, audio),
                Next::Ask(request) => {
                    self.tts_asked = Some(Instant::now());
                    self.request(request);
                }
                Next::Skip(generation) => self.report_played(generation, "not_ready"),
            }
        }
    }

    /// Sends `request` to the speech service (the queue only asks when one is set).
    fn request(&self, request: Request) {
        if let Some(endpoint) = self.tts.clone() {
            ask(endpoint, request, self.tx.clone());
        }
    }

    /// A synthesised sentence: a failure is a `tts_down` error; audio whose length is out of bounds for its characters
    /// is not played (VM-43, F3) and its text gets a `not_spoken` notice; the rest is queued on its generation (a stopped
    /// generation refuses it, F15).
    pub(crate) fn synth_done(&mut self, synth: Synth) {
        let Synth {
            request,
            elapsed,
            result,
        } = synth;
        let chars = request.text.chars().count();
        let asked = request.generation.is_some();
        if asked {
            emit(&Event::Notice {
                kind: "tts_synth".into(),
                detail: format!("{} ms for {chars} chars", elapsed.as_millis()),
                utt: None,
            });
        }
        let audio = match result {
            Ok(timed) if duration_ok_at(chars, timed.pcm.len(), SAMPLE_RATE, request.speed) => Some(Audio {
                pcm: timed.pcm,
                word_ends_ms: timed.word_ends_ms,
            }),
            Ok(_) => {
                if asked {
                    emit(&Event::Notice {
                        kind: "not_spoken".into(),
                        detail: NOT_SPOKEN.into(),
                        utt: None,
                    });
                }
                None
            }
            Err(error) => {
                if asked {
                    emit(&tts_event(&error));
                }
                None
            }
        };
        self.speech.done(&request, audio.as_ref());
        if let (None, Some(audio)) = (request.generation, &audio)
            && request.text != WARM_UP
        {
            if let Some(dir) = &self.phrase_dir {
                phrases::save(dir, &self.tts_name, &request, audio);
            }
            phrase_ready(&request);
        }
        match (request.generation, audio) {
            (Some(generation), Some(audio)) => self.queue_audio(generation, audio),
            (Some(generation), None) => self.report_played(generation, "failed"),
            (None, _) => {}
        }
        self.synthesise();
    }

    /// Queues one sentence's audio for playback (a stopped generation refuses it).
    fn queue_audio(&mut self, generation: u64, audio: Audio) {
        if self.repair.no_speaker {
            self.report_played(generation, "no_output");
            return;
        }
        let samples: Vec<f32> = audio.pcm.iter().map(|s| f32::from(*s) / 32768.0).collect();
        if !self.queue.enqueue(generation, resample_tts_to_capture(&samples)) {
            return;
        }
        if let Some(ends) = audio.word_ends_ms {
            self.word_ends.insert(generation, ends);
        }
        let ms = u64::try_from(audio.pcm.len()).unwrap_or(0) * 1000 / u64::from(SAMPLE_RATE);
        *self.audio_ms.entry(generation).or_insert(0) += ms;
    }

    fn stop(&mut self, generation: u64) {
        self.speech.stop(generation);
        if self.queue.stop(generation) {
            self.report_played(generation, "stopped");
        }
    }

    /// Sums the probe's energy over the window of its tone: 40 to 90 percent of the tone, after the canceller has converged.
    fn measure_probe(&mut self, base: u64, mic: &[f32], out: &[f32], near: &[f32]) {
        let Some(probe) = self.probe.as_mut() else {
            return;
        };
        let Some(start) = probe.tone_start else {
            return;
        };
        let win_lo = start + probe.len * 4 / 10;
        let win_hi = start + probe.len * 9 / 10;
        for (i, ((m, o), n)) in mic.iter().zip(out).zip(near).enumerate() {
            let t = base + i as u64;
            if t >= win_lo && t < win_hi {
                probe.sum_mic += f64::from(*m) * f64::from(*m);
                probe.sum_out += f64::from(*o) * f64::from(*o);
                probe.sum_near += f64::from(*n) * f64::from(*n);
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
        // Echo in, residual echo out: the noise floor of the window comes off both (see `Probe::sum_near`).
        let echo_in = probe.sum_mic - probe.sum_near;
        let echo_out = (probe.sum_out - probe.sum_near).max(probe.sum_mic * 1e-10).max(1e-18);
        let erle = if echo_in > 0.0 { db(echo_in / echo_out) } else { 0.0 };
        self.conclude(erle.min(99.0), probe.found);
    }

    /// The result of a probe: its ERLE, the sink state it found, the canceller state it sets, and `ready` after it.
    fn conclude(&mut self, erle: f64, found: &'static str) {
        let state = if erle >= PASS_DB {
            AecState::Ok
        } else {
            AecState::Failed
        };
        self.aec = if state == AecState::Ok { Aec::Ok } else { Aec::Failed };
        emit(&Event::ProbeResult {
            erle_db: erle,
            reference_state: found.into(),
        });
        self.apply_mode();
        if self.barge.probe_result(state, ms_of(self.timeline)).is_some() {
            emit(&Event::Notice {
                kind: "barge_off".into(),
                detail: BARGE_OFF_DETAIL.into(),
                utt: None,
            });
        }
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
        // Open mic without a healthy canceller is half-duplex (design 5.5): the mic is gated while a reply plays and
        // barge-in stays off (it is armed only by a passing probe), unless `headphones` trusts the mic. Push to talk has
        // no control on the TUI side yet, so without this the mic would never be forwarded. Operator decision pending
        // (see the status note).
        self.ptt_mode = self.requested == Mode::PushToTalk;
        if !self.ptt_mode && offer.mode == Mode::PushToTalk && !self.headphones {
            emit(&Event::Notice {
                kind: "half_duplex".into(),
                detail: HALF_DUPLEX_DETAIL.into(),
                utt: None,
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
    pub(crate) fn close(mut self) {
        // The tools are killed and reaped first, and the canceller unloaded: nothing of the devices outlives the session.
        if let Some(watch) = self.watch.take() {
            watch.stop();
        }
        self.close_devices();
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
            tx: std::sync::mpsc::channel().0,
            tts: None,
            live: false,
            output: None,
            capture: None,
            beside: Vec::new(),
            named_input: None,
            named_output: None,
            route: None,
            canceller_module: None,
            watch: None,
            devices_due: None,
            repair: Repair::default(),
            shut: 0,
            barge_allowed: true,
            unknown_is_headphones: false,
            ignores_others: true,
            converging: 0,
            held: false,
            sounds_until: 0,
            replied: None,
            phrase_dir: None,
            tts_name: String::new(),
            tts_voice: None,
            tts_asked: None,
            gate_closed: false,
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
            his: HisVoice::default(),
            unannounced: None,
            front: FrontEnd::new(),
            detector: None,
            ear: Ear::default(),
            turn: Turn::new(None, std::sync::mpsc::channel().0),
            switches: Switches::default(),
            mic_live: false,
            timeline: 0,
            probe: None,
            aec: Aec::Missing,
            barge: Barge::new(true),
            headphones: false,
            half: HalfDuplex::new(),
            playing_gen: None,
            #[cfg(test)]
            out_energy: 0.0,
            #[cfg(test)]
            last_voiced: false,
            audio_ms: std::collections::HashMap::new(),
            speech: SpeakQueue::default(),
            word_ends: std::collections::HashMap::new(),
            keep_alive_tick: 0,
        }
    }
}

/// Asks the speech service for `request` on a thread of its own; the answer comes back as `Msg::Synth`.
fn ask(endpoint: Endpoint, request: Request, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let started = Instant::now();
        let result = synthesize_timed(&endpoint, &request.text, &request.voice, request.speed);
        let _ = tx.send(Msg::Synth(Synth {
            request,
            elapsed: started.elapsed(),
            result,
        }));
    });
}

/// Tells the host that a phrase of `prepare` plays without a wait.
fn phrase_ready(request: &Request) {
    emit(&Event::Notice {
        kind: "phrase_ready".into(),
        detail: request.text.clone(),
        utt: None,
    });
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

/// The speech event of a segmenter decision, of the utterance `utt` (its start's id, see [`Event::SpeechStart`]).
fn report_decision(decision: Decision, utt: Option<u64>) {
    match decision {
        Decision::Start { onset } => emit(&Event::SpeechStart {
            t_ms: ms_of(onset),
            utt,
        }),
        Decision::End {
            at,
            voiced_ms,
            audio_ms,
        } => emit(&Event::SpeechEnd {
            t_ms: ms_of(at),
            voiced_ms,
            audio_ms,
            utt,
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
mod fault_tests;

#[cfg(test)]
mod tests {
    use super::{Aec, FRAME, Session};
    use crate::vad::Decision;

    /// The listening mode follows the request and the canceller. Open mic is open mic whatever the canceller says: with a
    /// healthy one it is full duplex, without one it is half duplex (design 5.5, operator 2026-12-21).
    #[test]
    fn open_mic_follows_the_canceller_state() {
        let mut session = Session::for_test();
        session.apply_mode();
        assert!(!session.ptt_mode, "no probe has run: open mic, half duplex");
        session.aec = Aec::Ok;
        session.apply_mode();
        assert!(!session.ptt_mode, "a passing probe: open mic");
        session.aec = Aec::Failed;
        session.apply_mode();
        assert!(!session.ptt_mode, "a failing probe: still open mic, half duplex");
    }

    /// A push-to-talk release ends the open utterance at the release frame, and the frames after it are not an end.
    #[test]
    fn a_push_to_talk_release_ends_the_utterance_at_the_release_frame() {
        let mut session = Session::for_test();
        let frame = FRAME as u64;
        let started = (0..6).any(|i| matches!(session.segment(i * frame, true, true), Some(Decision::Start { .. })));
        assert!(started, "five voiced frames open an utterance");
        let release = 6 * frame;
        match session.segment(release, false, false) {
            Some(Decision::End { at, .. }) => assert_eq!(at, release, "the end is the release frame's start"),
            other => panic!("a release must end the utterance, got {other:?}"),
        }
        assert!(
            session.segment(release + frame, true, false).is_none(),
            "no utterance is open after the release: an unvoiced frame is not an end"
        );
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

    /// VM-58: the reference sink stays RUNNING while voice is on. A sink that went SUSPENDED is woken by the keep-alive
    /// within a second, and after a minute with no speech it is RUNNING (F2).
    #[test]
    fn vm58_reference_sink_stays_running_with_the_keep_alive() {
        let mut session = Session::for_test();
        session.suspend();
        assert_eq!(session.sink_state(), "suspended", "the sink was lost");
        for _ in 0..40 {
            session.frame(&[0; FRAME]);
        }
        assert_eq!(
            session.sink_state(),
            "running",
            "VM-58: the keep-alive wakes the sink within a second"
        );
        session.suspend();
        for _ in 0..(60 * 16_000 / FRAME) {
            session.frame(&[0; FRAME]);
        }
        assert_eq!(
            session.sink_state(),
            "running",
            "VM-58: after 60 s with no speech the reference sink is RUNNING"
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

    /// The loopback case (operator, 2026-12-21): a reply plays and the mic hears it. With no passing probe the mic closes
    /// with the first played sample, so the reply is not heard as speech, and barge-in is not armed.
    #[test]
    fn a_reply_closes_the_mic_from_its_first_sample_without_a_probe() {
        let mut session = Session::for_test();
        session.apply_mode();
        assert!(!session.ptt_mode, "open mic");
        session.queue.enqueue(1, vec![0.2; crate::dsp::FRAME * 4]);
        session.frame(&[0; crate::dsp::FRAME]);
        assert!(
            session.half.closed(session.timeline, false),
            "the mic is gated while the reply plays, without a canceller"
        );
        assert!(!session.barge.armed(), "barge-in is armed only by a passing probe");
    }

    /// Headphones (`voice.bargeInWithoutCanceller`): with no canceller and no probe, a reply plays with the mic open
    /// (no gate), and barge-in is armed. Without the setting the same reply closes the mic (the test above).
    #[test]
    fn headphones_keep_the_mic_open_while_a_reply_plays_and_arm_barge_in() {
        let mut session = Session::for_test();
        session.headphones = true;
        session.barge = spidair_voice::barge::Barge::new(true).without_canceller(true);
        session.barge.voice_on(0);
        session.apply_mode();
        assert!(!session.ptt_mode, "open mic");
        session.queue.enqueue(1, vec![0.2; crate::dsp::FRAME * 4]);
        session.frame(&[0; crate::dsp::FRAME]);
        assert!(
            !session.gate_closed,
            "no half duplex: the mic is open while the reply plays"
        );
        assert!(session.barge.armed(), "barge-in is armed without a passing probe");
        assert_eq!(
            session.aec,
            super::Aec::Missing,
            "no probe ran: the canceller state is unchanged"
        );
    }

    /// Headphones, found with a real utterance (operator, 2026-12-21): the user's voice over a playing reply lost its tail
    /// ("Actually, tell me." for "Actually, tell me the weather in Istanbul tomorrow."), because the canceller was fed
    /// the reply as a reference and treated the user's voice as echo. With headphones there is no echo: the near end must
    /// come through as loud with a reply playing as without.
    #[test]
    fn headphones_do_not_cancel_the_users_voice_while_a_reply_plays() {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_precision_loss,
            clippy::excessive_nesting,
            reason = "test: a synthetic tone of a few thousand samples"
        )]
        fn near_energy(reply: bool) -> f32 {
            let mut session = Session::for_test();
            session.headphones = true;
            session.linked = true;
            session.apply_mode();
            if reply {
                let speech: Vec<f32> = (0..crate::dsp::FRAME * 400)
                    .map(|i| 0.3 * ((i as f32) * 0.05).sin() * (1.0 + ((i as f32) * 0.0007).sin()))
                    .collect();
                session.queue.enqueue(1, speech);
            }
            for n in 0..300 {
                let near: Vec<i16> = (0..crate::dsp::FRAME)
                    .map(|i| {
                        let t = (n * crate::dsp::FRAME + i) as f32;
                        (9000.0 * (t * 0.11).sin() * (1.0 + (t * 0.002).sin())) as i16
                    })
                    .collect();
                session.frame(&near);
            }
            session.out_energy
        }
        let alone = near_energy(false);
        let over_reply = near_energy(true);
        assert!(
            over_reply > alone * 0.7,
            "the user's voice over a reply keeps its energy: {over_reply} vs {alone}"
        );
    }

    /// Keep-alive silence is not a reply: with the sink kept running and no reply queued, the mic stays open (the gate is
    /// closed only by reply audio, operator 2026-12-21: the mic was never heard).
    #[test]
    fn keep_alive_silence_without_a_reply_leaves_the_mic_open() {
        let mut session = Session::for_test();
        session.apply_mode();
        session.keep_alive();
        for _ in 0..50 {
            session.frame(&[0; crate::dsp::FRAME]);
        }
        assert!(
            !session.half.closed(session.timeline, false),
            "no reply: the mic is open"
        );
        assert!(!session.gate_closed, "no gate notice for keep-alive silence");
    }
}
