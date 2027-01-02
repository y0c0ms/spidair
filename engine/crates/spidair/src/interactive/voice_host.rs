//! Voice mode's host side (design 4.1 to 4.3; spec VM-90 to VM-98 for the panel): the helper process `spidair-voice-io` while
//! voice is on, its events, the spoken answer and the spoken prompts. The panel keeps the screen state
//! ([`spidair_tui::voice`]); this module does the I/O. With voice off there is no helper and no thread (VM-190).
//!
//! - On (Alt+V, the round button, `voice.startWithVoice`): the helper starts with the settings as its `open`. Its JSON
//!   lines are read on a thread and mapped to the panel's events (`UiRequest::Voice`).
//! - A final transcript is a prompt: a steer while the agent runs, else a prompt, through the command channel, so the
//!   typed-prompt path applies to it.
//! - What is said and when is [`talk`]'s: the reply turned into speech, the engine's own words while the agent works, held
//!   half sentences and the echo rule. This module carries out its [`talk::Act`]s.
//! - Off: the helper is closed.
//! - One session of this machine at a time has the microphone (`voice-owner.json` in the agent directory): two sessions that
//!   listen would both act on one sentence.

use ext_voice::{Act as ControlAct, Control, decide};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command as Process, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use spidair_agent::Agent;
use spidair_tui::app::{AppCommand, UiRequest};
use spidair_tui::voice::VoiceCommand;
use spidair_tui::voice::status::{
    HELPER_STOPPED, MIC_STOPPED, TRANSCRIPTION_DOWN, TRANSCRIPTION_LOST, TRANSCRIPTION_WAITS,
};
use spidair_tui::voice::strip::SpeechEvent;
use spidair_types::{
    AgentEvent, AssistantEvent, AssistantMessage, Message, StopReason, VOICE_OFF_NOTE, WaitReason, is_spoken,
    voice_note_due, voice_off_due, without_voice_note,
};
use spidair_voice::ack::all_phrases;
use spidair_voice::config::{ModeSetting, VoiceConfig};
use spidair_voice::owner::{Claim, Owner, OwnerFile, is_live, pid_alive};
use spidair_voice::protocol::{Command, Event, Open, command_line, decode_event};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, WeakUnboundedSender, unbounded_channel};

use self::talk::{Act, Manners, Talk, Voiced, voice_prompt};
use super::Controls;
use crate::restart::VoiceBefore;

mod approvals;
mod borrow;
#[cfg(test)]
mod config_tests;
mod dictation;
mod talk;

pub(super) use approvals::with_voice;

/// The helper's file name (the install puts it beside spidair, as `spidair-pdf` is).
const HELPER: &str = "spidair-voice-io";
/// The environment variable that names the helper's path (tests, a build outside the install directory).
const HELPER_ENV: &str = "SPIDAIR_VOICE_IO";
/// How long a closed helper gets to exit before it is killed.
const CLOSE_GRACE: Duration = Duration::from_secs(2);
/// How often the clock is put to [`talk`] (held sentences, acknowledgements, progress words).
const TICK: Duration = Duration::from_millis(100);

// The stand-in for the helper is a shell command.
#[cfg(test)]
#[cfg(unix)]
mod helper_tests;

/// How often the settings file is looked at while voice is on.
const LOOK_AT_SETTINGS: Duration = Duration::from_secs(1);
/// Where the engine's own phrases are kept in the agent directory, spoken.
const PHRASE_DIR: &str = "voice-phrases";
/// `voice.mode` left push to talk: the microphone is not opened by a setting.
const STILL_MUTED: &str = "The mic is still muted: alt+u opens it";

/// The notices the host shows (the strip's texts; the failures name no transcript or answer text).
const NO_ENDPOINTS: &str = "Voice needs voice.sttUrl and voice.ttsUrl in settings.json";
const NO_HELPER: &str = "The voice helper spidair-voice-io is not next to spidair";
const SPEECH_DOWN: &str = "Speech is off: the speech service did not answer; text answers continue";
const NO_MIC: &str = "No microphone found: voice is off";
const VOICE_NO_THREAD: &str = "Voice is off: its threads could not be started";
const NO_SPEAKER: &str = "No speaker found: answers stay as text";
const DEVICE_LOST: &str = "The audio device was lost: the default is used";
const HELPER_ERROR: &str = "The voice helper reported an error";
/// What was heard came from another program.
const OTHER_AUDIO: &str = "Heard other audio on this PC: not sent";
/// Push to talk without a key of its own: the mute key does it.
const PUSH_TO_TALK: &str = "Push to talk: the mic starts muted; alt+u opens and closes it";
/// A restart by a build that does not carry voice over, after spoken messages.
const OFF_SINCE_RESTART: &str = "Voice is off since the restart: alt+v turns it on";
const DETECTOR_DOWN: &str = "The speech detector did not load: voice is off";

/// Starts a thread of the voice host, named `voice-*`: with voice off the engine has none (VM-190), and the name is
/// how that is checked. The error is the caller's to report: a voice session without its thread does not work.
fn spawn(name: &str, run: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    #[cfg(test)]
    if FAIL_NEXT_SPAWN.swap(false, Ordering::SeqCst) {
        return Err(std::io::Error::other("injected thread failure"));
    }
    std::thread::Builder::new().name(name.to_owned()).spawn(run).map(|_| ())
}

/// Test-only: makes the next [`spawn`] fail, to see what the caller does without a thread.
#[cfg(test)]
static FAIL_NEXT_SPAWN: AtomicBool = AtomicBool::new(false);

/// Logs one voice step to `spidair.log` (timings, counts and kinds; never the transcript or the answer text).
fn log(line: &str) {
    spidair_types::log_line(&format!("voice: {line}"));
}

/// The helper's path: `$SPIDAIR_VOICE_IO`, else `spidair-voice-io` beside the running binary.
fn helper_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(HELPER_ENV) {
        return Some(PathBuf::from(path));
    }
    let exe = std::env::current_exe().ok()?;
    let beside = exe.parent()?.join(format!("{HELPER}{}", std::env::consts::EXE_SUFFIX));
    beside.is_file().then_some(beside)
}

/// The voice settings of the agent's `settings.json` (its `voice` object). A file that cannot be read counts as none.
fn read_config(agent_dir: &Path) -> Result<VoiceConfig, String> {
    let root: serde_json::Value = std::fs::read_to_string(agent_dir.join("settings.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(serde_json::Value::Null);
    let map = root
        .get("voice")
        .and_then(serde_json::Value::as_object)
        .cloned()
        .unwrap_or_default();
    let flat: serde_json::Map<String, serde_json::Value> = map
        .into_iter()
        .map(|(key, value)| (format!("voice.{key}"), value))
        .collect();
    let config = VoiceConfig::from_map(&flat).map_err(|e| e.to_string())?;
    match spidair_voice::config::https_endpoint(&config) {
        Some(key) => Err(format!("{key}: no https:// yet, use http://")),
        None => Ok(config),
    }
}

/// What the host reaches the app and the agent with. Cheap to clone; the command channel is weak, so a host that outlives
/// the app does not keep the command loop alive.
#[derive(Clone)]
struct Link {
    ui: UnboundedSender<UiRequest>,
    agent: Agent,
    commands: WeakUnboundedSender<AppCommand>,
}

impl Link {
    fn show(&self, event: SpeechEvent) {
        self.ui.send(UiRequest::Voice(event)).ok();
    }

    fn notice(&self, text: &str) {
        self.show(SpeechEvent::Notice(text.to_owned()));
    }

    /// Sends `command` to the session's command loop, unless it has ended.
    fn command(&self, command: AppCommand) {
        if let Some(commands) = self.commands.upgrade() {
            commands.send(command).ok();
        }
    }
}

/// The text of an assistant message's text blocks.
fn text_of(content: &[spidair_types::ContentBlock]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            spidair_types::ContentBlock::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

/// One running helper: its process and its stdin. Its stdout is read by a thread that holds the session id.
struct Helper {
    child: Child,
    stdin: ChildStdin,
}

/// The notice of voice mode when the session `owner` has the microphone.
fn taken_by(owner: &str) -> String {
    format!("Voice is on in another session ({owner}): turn it off there first")
}

/// The owner file of the session with voice on, in the agent dir.
const OWNER_FILE: &str = "voice-owner.json";

/// This session's hold on the microphone, given back when it is dropped.
struct Hold {
    file: OwnerFile,
    me: Owner,
}

impl Hold {
    /// How often the hold is renewed: well inside the 20 s after which it counts as abandoned.
    const BEAT: Duration = Duration::from_secs(5);

    /// Takes the microphone for the session named `name`; `Err` is the name of the session that has it.
    fn take(agent_dir: &Path, name: String, id: u64) -> Result<Self, String> {
        Self::claim(agent_dir.join(OWNER_FILE), true, name, id)
    }

    /// Takes the microphone for one recording of hold to speak. A session with voice on mutes itself for it; `Err` names
    /// the session that keeps it: one that does not mute, or one that records.
    fn borrow(agent_dir: &Path, name: String, id: u64) -> Result<Self, String> {
        let now = spidair_types::ids::now_ms();
        let keeps = OwnerFile::new(agent_dir.join(OWNER_FILE))
            .holder()
            .ok()
            .flatten()
            .filter(|owner| {
                !owner.yields && owner.pid != std::process::id() && is_live(owner, now, pid_alive(owner.pid))
            });
        match keeps {
            Some(owner) => Err(owner.name),
            None => Self::claim(agent_dir.join(borrow::BORROW_FILE), false, name, id),
        }
    }

    fn claim(path: PathBuf, yields: bool, name: String, id: u64) -> Result<Self, String> {
        let pid = std::process::id();
        let hold = Self {
            file: OwnerFile::new(path),
            me: Owner {
                session_id: format!("{pid}-{id}"),
                name,
                pid,
                heartbeat_ms: 0,
                yields,
            },
        };
        hold.renew().map(|()| hold)
    }

    /// Takes or keeps the microphone. A file that cannot be used does not keep voice from working.
    fn renew(&self) -> Result<(), String> {
        let now = spidair_types::ids::now_ms();
        let me = Owner {
            heartbeat_ms: now,
            ..self.me.clone()
        };
        // A holder with this very pid is this process before a restart (`exec` keeps the pid): it is gone.
        let alive = |owner: &Owner| owner.pid != me.pid && pid_alive(owner.pid);
        match self.file.claim(&me, now, alive) {
            Ok(Claim::Refused { owner }) => Err(owner),
            Ok(Claim::Taken) => Ok(()),
            Err(e) => {
                log(&format!("the owner file is not usable: {e}"));
                Ok(())
            }
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        if let Err(e) = self.file.release(&self.me.session_id) {
            log(&format!("the owner file was not released: {e}"));
        }
    }
}

/// One voice session of the helper: the helper and the conversation as voice follows it.
struct Live {
    id: u64,
    helper: Helper,
    link: Link,
    voice: String,
    speed: f64,
    talk: Talk,
    /// The utterance's end, for the `stt` timing.
    speech_end: Option<Instant>,
    /// A prompt with the voice note was sent and the conversation does not show it yet.
    note_queued: bool,
    /// The settings as they are used, where they are read again, and the state of the file when they last were.
    config: VoiceConfig,
    agent_dir: PathBuf,
    settings_seen: Option<SettingsStamp>,
    looked: Instant,
    /// The microphone is this session's for as long as the helper runs.
    hold: Arc<Hold>,
    /// The recording of hold to speak on this helper's mic, by the number the screen gave it.
    hold_id: Option<u32>,
    /// The recordings of other sessions, during which this one hears nothing.
    borrowed: borrow::Borrowed,
    /// The approval questions read and answered by voice: the utterances that begin in their windows (see `approvals`).
    questions: approvals::Questions,
}

/// What tells that the settings file was changed.
type SettingsStamp = (std::time::SystemTime, u64);

fn settings_stamp(agent_dir: &Path) -> Option<SettingsStamp> {
    let file = std::fs::metadata(agent_dir.join("settings.json")).ok()?;
    Some((file.modified().ok()?, file.len()))
}

/// Whether the settings file last looked at at `looked` is to be looked at again.
fn is_due(looked: Instant, now: Instant) -> bool {
    now.saturating_duration_since(looked) >= LOOK_AT_SETTINGS
}

/// The settings [`Talk`] follows.
fn manners(config: &VoiceConfig) -> Manners {
    Manners {
        acknowledge: config.acknowledge,
        progress_every: Duration::from_secs(u64::from(config.spoken_progress_sec)),
        interrupts: config.barge_in,
    }
}

/// The voice runtime of the session. Holds nothing while voice is off.
#[derive(Default)]
pub(crate) struct Voice {
    live: Mutex<Option<Live>>,
    /// The recording of hold to speak with voice off.
    dictation: Mutex<Option<dictation::Dictation>>,
    desk: Mutex<Option<dictation::Desk>>,
    next_id: AtomicU64,
    /// The mic is muted. It outlives a helper: a new one listens until it is told, and the panel goes on saying "Muted".
    muted: AtomicBool,
    /// Voice was turned off after it was last turned on, and that "on" may still wait in the command queue: it then starts
    /// nothing (see [`ahead_of_the_queue`]).
    off_again: AtomicBool,
    /// A typed message with the note that voice is off was sent and the conversation does not show it yet.
    off_noted: AtomicBool,
    /// The helper to start instead of the installed one.
    helper: Option<PathBuf>,
}

impl Voice {
    /// Renews the hold on the microphone while voice session `id` runs. A machine that slept may have lost it to another
    /// session: this one then stops listening.
    fn keep(self: &Arc<Self>, id: u64, hold: &Arc<Hold>) -> std::io::Result<()> {
        let (voice, hold) = (Arc::downgrade(self), Arc::downgrade(hold));
        spawn("voice-hold", move || {
            // `None` once the session is over and its hold is gone.
            let renewed = || {
                std::thread::sleep(Hold::BEAT);
                hold.upgrade().map(|hold| hold.renew())
            };
            let ended = std::iter::repeat_with(renewed).find(|renewed| !matches!(renewed, Some(Ok(()))));
            if let (Some(Some(Err(owner))), Some(voice)) = (ended, voice.upgrade()) {
                voice.end(id, &taken_by(&owner));
            }
        })
    }

    /// Ends voice session `id`, if it is still the one in place, and says why.
    fn end(&self, id: u64, notice: &str) {
        if let Some(live) = self.lock().take_if(|live| live.id == id) {
            live.link.show(SpeechEvent::Power(false));
            live.link.notice(notice);
            live.close();
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<Live>> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a voice session runs (its helper is up).
    fn is_on(&self) -> bool {
        self.lock().is_some()
    }

    /// Makes `live`, whose helper was told `muted`, the session in place, and ends the one before.
    fn put_in_place(&self, mut live: Live, muted: bool) {
        let mut place = self.lock();
        // A mute pressed since then found no session to tell.
        let now_muted = self.muted.load(Ordering::SeqCst);
        if now_muted != muted {
            live.helper.send(&Command::Mute { on: now_muted });
        }
        let previous = place.replace(live);
        drop(place);
        if let Some(previous) = previous {
            previous.close();
        }
    }

    /// Starts the helper with `config` (voice on). A helper that cannot start turns the strip off with a notice.
    fn start(self: &Arc<Self>, link: Link, config: &VoiceConfig, agent_dir: &Path, name: String) {
        let (Some(stt_url), Some(tts_url)) = (config.stt_url.clone(), config.tts_url.clone()) else {
            link.show(SpeechEvent::Power(false));
            link.notice(NO_ENDPOINTS);
            return;
        };
        let Some(path) = self.helper.clone().or_else(helper_path) else {
            link.show(SpeechEvent::Power(false));
            link.notice(NO_HELPER);
            return;
        };
        // The helper of before gives the microphone back first, and so does hold to speak: its words still come.
        self.stop();
        self.finish_recording();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let hold = match Hold::take(agent_dir, name, id) {
            Ok(hold) => Arc::new(hold),
            Err(owner) => {
                link.show(SpeechEvent::Power(false));
                link.notice(&taken_by(&owner));
                return;
            }
        };
        let Some((mut helper, stdout)) = Helper::spawn(&path) else {
            link.show(SpeechEvent::Power(false));
            link.notice(NO_HELPER);
            return;
        };
        log(&format!(
            "helper started (pid {}, mode {:?})",
            helper.child.id(),
            config.mode
        ));
        helper.send(&Command::Open(open_of(config, stt_url, tts_url, agent_dir)));
        if config.mode == ModeSetting::PushToTalk {
            self.muted.store(true, Ordering::SeqCst);
            link.show(SpeechEvent::Note(PUSH_TO_TALK.to_owned()));
        }
        let muted = self.muted.load(Ordering::SeqCst);
        if muted {
            helper.send(&Command::Mute { on: true });
        }
        link.show(SpeechEvent::Muted(muted));
        link.show(SpeechEvent::Speed(panel_speed(config.speed.get())));
        let mut live = Live {
            id,
            helper,
            link,
            voice: config.voice.clone(),
            speed: config.speed.get(),
            talk: Talk::new(manners(config)),
            speech_end: None,
            note_queued: false,
            config: config.clone(),
            agent_dir: agent_dir.to_path_buf(),
            settings_seen: settings_stamp(agent_dir),
            looked: Instant::now(),
            hold: Arc::clone(&hold),
            hold_id: None,
            borrowed: borrow::Borrowed::default(),
            questions: approvals::Questions::new(approvals::clock_ms()),
        };
        live.prepare_phrases();
        let acts = live.speak_at(config.speed.get(), false);
        live.run(acts);
        self.put_in_place(live, muted);
        if let Err(error) = self.spawn_session_threads(id, &hold, stdout) {
            log(&format!("voice threads could not start: {error}"));
            self.end(id, VOICE_NO_THREAD);
        }
    }

    /// Starts the threads a voice session `id` runs with: its microphone hold, its helper's events and its clock. A
    /// failure is reported to the caller, which closes the session.
    fn spawn_session_threads(self: &Arc<Self>, id: u64, hold: &Arc<Hold>, stdout: ChildStdout) -> std::io::Result<()> {
        self.keep(id, hold)?;
        let voice = Arc::clone(self);
        spawn("voice-events", move || read_events(stdout, id, &voice))?;
        let voice = Arc::clone(self);
        spawn("voice-clock", move || run_clock(&voice, id))
    }

    /// Puts the clock to the session `id`; false once it is gone.
    fn tick(&self, id: u64) -> bool {
        let mut guard = self.lock();
        let Some(live) = guard.as_mut().filter(|live| live.id == id) else {
            return false;
        };
        let now = Instant::now();
        let mut acts = Vec::new();
        live.talk.tick(now, &mut acts);
        live.run(acts);
        live.follow_borrow(self.muted.load(Ordering::SeqCst));
        if is_due(live.looked, now) {
            live.looked = now;
            self.follow_settings(live);
        }
        true
    }

    /// The listening mode changed: push to talk closes the mic, and no setting opens it.
    fn follow_mode(&self, mode: ModeSetting, live: &mut Live) {
        let talk_key = mode == ModeSetting::PushToTalk;
        if talk_key && !self.muted.swap(true, Ordering::SeqCst) {
            live.helper.send(&Command::Mute { on: true });
            live.link.show(SpeechEvent::Muted(true));
        }
        if self.muted.load(Ordering::SeqCst) {
            let note = if talk_key { PUSH_TO_TALK } else { STILL_MUTED };
            live.link.show(SpeechEvent::Note(note.to_owned()));
        }
    }

    /// Takes over a change of the voice settings, made in the Settings tab or in the file, while voice is on (operator,
    /// 2026-12-27: a setting that was turned off went on until voice was).
    fn follow_settings(&self, live: &mut Live) {
        let seen = settings_stamp(&live.agent_dir);
        if seen == live.settings_seen {
            return;
        }
        live.settings_seen = seen;
        match read_config(&live.agent_dir) {
            Ok(config) => {
                if config.mode != live.config.mode {
                    self.follow_mode(config.mode, live);
                }
                if config != live.config {
                    live.take_over(config);
                }
            }
            Err(text) => live.link.notice(&text),
        }
    }

    /// A prompt, follow-up or steer the user typed (a spoken one is told by its tag).
    pub(crate) fn typed(&self, text: &str) {
        if let Some(live) = self.lock().as_mut() {
            live.talk.typed(text);
        }
    }

    /// Whether the message `typed` tells the agent that voice is off (see [`voice_off_due`]). It is asked once for each
    /// message that is sent.
    pub(super) fn off_note_due(&self, agent: &Agent, typed: &str) -> bool {
        if is_spoken(typed) || self.lock().is_some() || !agent.read_messages(voice_off_due) {
            return false;
        }
        !self.off_noted.swap(true, Ordering::SeqCst)
    }

    /// The messages that were sent and not delivered came back: the note goes with the next one.
    pub(super) fn off_note_taken_back(&self) {
        self.off_noted.store(false, Ordering::SeqCst);
    }

    /// What a restart takes along of voice mode while it is on.
    pub(super) fn carried(&self) -> Option<serde_json::Value> {
        self.lock()
            .is_some()
            .then(|| serde_json::json!({"muted": self.muted.load(Ordering::SeqCst)}))
    }

    /// Voice off: the helper is closed and nothing of the session remains.
    fn stop(&self) {
        let live = self.lock().take();
        if let Some(live) = live {
            live.close();
        }
    }

    /// What the panel asks is done as it is pressed, not after what the command queue still has to do (a `/compact` takes
    /// minutes, and the room is heard meanwhile). Only an "on" is returned, to take its turn: it reads the settings, which a
    /// command before it may be saving.
    fn at_once(self: &Arc<Self>, command: VoiceCommand) -> Option<VoiceCommand> {
        if let Some(ask) = dictation::ask_of(command) {
            self.hold(ask);
            return None;
        }
        match command {
            VoiceCommand::On => {
                self.off_again.store(false, Ordering::SeqCst);
                return Some(command);
            }
            VoiceCommand::Off => {
                self.off_again.store(true, Ordering::SeqCst);
                self.stop();
            }
            other => self.command(other),
        }
        None
    }

    /// The run was stopped (Esc): so is the rest of what it said.
    pub(super) fn run_aborted(&self) {
        self.command(VoiceCommand::Stop);
    }

    /// A command of the panel while voice is on.
    fn command(&self, command: VoiceCommand) {
        if let VoiceCommand::Mute(on) = command {
            self.muted.store(on, Ordering::SeqCst);
        }
        let mut guard = self.lock();
        let Some(live) = guard.as_mut() else { return };
        match command {
            VoiceCommand::On | VoiceCommand::Off | VoiceCommand::Hold(_) => {}
            VoiceCommand::Mute(on) => live.helper.send(&Command::Mute {
                on: on || live.borrowed.now,
            }),
            VoiceCommand::Stop => live.stop_speech(),
            VoiceCommand::Speed(speed) => {
                let acts = live.speak_at(f64::from(speed.hundredths()) / 100.0, false);
                live.run(acts);
            }
        }
        // The mic key ends a reply that is read out (operator, 2026-12-28), as Esc does.
        if matches!(command, VoiceCommand::Mute(_)) && live.talk.is_reading() {
            live.stop_speech();
        }
    }

    /// An event of the agent's relay: the start and the streamed text of each assistant message (the answer).
    pub(crate) fn agent_event(&self, event: &AgentEvent) {
        let delivered = match event {
            AgentEvent::MessageEnd { message } => {
                matches!(&**message, Message::User(user) if user.content.text().starts_with(VOICE_OFF_NOTE))
            }
            AgentEvent::AgentEnd { .. } => true,
            _ => false,
        };
        if delivered {
            self.off_noted.store(false, Ordering::SeqCst);
        }
        let mut guard = self.lock();
        if let Some(live) = guard.as_mut() {
            live.agent_event(event);
        }
    }

    /// One line of the helper, from its reader thread. A line of a session that is gone is dropped.
    fn helper_event(&self, id: u64, event: Event) {
        let mut guard = self.lock();
        let Some(live) = guard.as_mut().filter(|live| live.id == id) else {
            return;
        };
        if let Some(event) = live.borrowed.pass(event)
            && live.apply(event)
            && let Some(live) = guard.take()
        {
            live.close();
        }
    }

    /// The helper's stdout ended: a crash or an exit. Voice is off, with the failure on screen (F16); a session that was
    /// closed on purpose has no entry any more and says nothing.
    fn helper_gone(&self, id: u64) {
        let mut guard = self.lock();
        if guard.as_ref().is_some_and(|live| live.id == id)
            && let Some(live) = guard.take()
        {
            log("helper stopped (its output ended)");
            live.link.show(SpeechEvent::Power(false));
            live.link.notice(HELPER_STOPPED);
            let mut live = live;
            live.dictation_ends();
            reap(live.helper.child, false, Some(live.hold));
        }
    }
}

/// What the helper is opened with.
fn open_of(config: &VoiceConfig, stt_url: String, tts_url: String, agent_dir: &Path) -> Open {
    Open {
        device_in: config.input_device.clone(),
        device_out: config.output_device.clone(),
        // Push to talk too: the helper then waits for a talk key, and there is none. The mute key takes its place.
        mode: "open_mic".to_owned(),
        silence_ms: config.silence_ms,
        mic_file: None,
        sink: None,
        reference_map: None,
        rig_suspend_sink: None,
        rig_pcm_dir: None,
        stt_url: Some(stt_url),
        stt_model: config.stt_model.clone(),
        stt_fallback_url: config.stt_fallback_url.clone(),
        tts_url: Some(tts_url),
        barge_in: Some(config.barge_in),
        barge_in_without_canceller: Some(config.barge_in_without_canceller),
        ignore_other_audio: Some(config.ignore_other_audio),
        phrase_dir: Some(agent_dir.join(PHRASE_DIR).display().to_string()),
    }
}

/// Advances voice session `id` a tick at a time until it ends.
fn run_clock(voice: &Voice, id: u64) {
    while voice.tick(id) {
        std::thread::sleep(TICK);
    }
}

/// Reads the helper's events until its stdout ends, then reports the end.
fn read_events(stdout: ChildStdout, id: u64, voice: &Voice) {
    for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        if let Ok(event) = decode_event(&line) {
            voice.helper_event(id, event);
        }
    }
    voice.helper_gone(id);
}

impl Helper {
    /// Starts the helper at `path`; its events come on the output.
    fn spawn(path: &Path) -> Option<(Self, ChildStdout)> {
        let mut process = Process::new(path);
        process
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // A group of its own: a terminal that closes hangs up this process and not the helper, which then sees its input
        // end and unloads the echo canceller (found 2026-12-24: the module stayed loaded after the terminal closed).
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut process, 0);
        let mut child = process.spawn().ok()?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            reap(child, false, None);
            return None;
        };
        Some((Self { child, stdin }, stdout))
    }

    /// Writes one command line. A helper that has gone is found by its reader, so a failed write is not reported here.
    fn send(&mut self, command: &Command) {
        let _ = self
            .stdin
            .write_all(command_line(command).as_bytes())
            .and_then(|()| self.stdin.flush());
    }
}

impl Live {
    /// Mutes the mic and the reply while another session records by hold to speak, and goes on after it.
    fn follow_borrow(&mut self, muted: bool) {
        let now = borrow::is_borrowed(&self.agent_dir);
        if now == self.borrowed.now {
            return;
        }
        self.borrowed.set(now);
        self.helper.send(&Command::Mute { on: now || muted });
        self.helper.send(&Command::Hold { on: now });
    }

    /// Has the helper render the engine's own phrases, so they play without a wait.
    fn prepare_phrases(&mut self) {
        self.talk.phrases_gone();
        if !self.config.acknowledge {
            return;
        }
        self.helper.send(&Command::Prepare {
            texts: all_phrases().into_iter().map(str::to_owned).collect(),
            voice: self.voice.clone(),
            speed: self.speed,
        });
    }

    /// Uses `config` from now on. What the helper needs of it is sent only when that changed: it may open the devices again.
    fn take_over(&mut self, config: VoiceConfig) {
        let (Some(stt_url), Some(tts_url)) = (config.stt_url.clone(), config.tts_url.clone()) else {
            self.link.notice(NO_ENDPOINTS);
            return;
        };
        let before = std::mem::replace(&mut self.config, config);
        let config = &self.config;
        log("the settings changed: they are used from now on");
        let open = open_of(config, stt_url, tts_url, &self.agent_dir);
        let was = open_of(
            &before,
            before.stt_url.clone().unwrap_or_default(),
            before.tts_url.clone().unwrap_or_default(),
            &self.agent_dir,
        );
        self.talk.set_manners(manners(config));
        // The speed of the panel is this session's: only a new one in the settings changes it.
        let sounds_new = before.voice != config.voice || before.tts_url != config.tts_url;
        self.voice.clone_from(&config.voice);
        if before.speed != config.speed {
            self.link.show(SpeechEvent::Speed(panel_speed(config.speed.get())));
        }
        let speaks_now = config.acknowledge && !before.acknowledge;
        if open != was {
            self.helper.send(&Command::Configure(open));
        }
        if before.speed != config.speed || sounds_new {
            let speed = if before.speed == config.speed {
                self.speed
            } else {
                config.speed.get()
            };
            let acts = self.speak_at(speed, sounds_new);
            self.run(acts);
        }
        if speaks_now && !sounds_new {
            self.prepare_phrases();
        }
    }

    /// Plays at `speed` from now on, and with `anew` speaks in another voice from the next sentence on.
    fn speak_at(&mut self, speed: f64, anew: bool) -> Vec<Act> {
        // A sentence carries the speed it starts at; only a change is told on its own, for what plays.
        if (speed - self.speed).abs() > f64::EPSILON {
            self.speed = speed;
            self.helper.send(&Command::Tempo { speed });
        }
        let mut acts = Vec::new();
        self.talk.tempo(speed, Instant::now(), &mut acts);
        if anew {
            self.prepare_phrases();
            self.talk.voice_changed(Instant::now(), &mut acts);
        }
        acts
    }

    /// Carries out what [`Talk`] asks.
    fn run(&mut self, acts: Vec<Act>) {
        for act in acts {
            match act {
                Act::Speak {
                    generation,
                    text,
                    ahead,
                } => self.helper.send(&Command::Speak {
                    generation,
                    text,
                    voice: self.voice.clone(),
                    speed: self.speed,
                    ahead,
                }),
                Act::Hold(on) => self.helper.send(&Command::Hold { on }),
                Act::Stop { generation } => self.helper.send(&Command::Stop { generation }),
                Act::Show(event) => self.link.show(event),
                Act::Send(text) => self.send_prompt(&text),
                Act::Command(control) => self.control(control, Instant::now()),
                Act::Open(name) => self.open_view(name),
                Act::Distrust => self.helper.send(&Command::DistrustCanceller),
                Act::Log(line) => log(&line),
            }
        }
    }

    /// Applies one helper event; true when voice must turn off (the device or the detector is gone).
    #[expect(
        clippy::excessive_nesting,
        clippy::too_many_lines,
        reason = "a voice worker: the shape follows the protocol steps and the event loop"
    )]
    fn apply(&mut self, event: Event) -> bool {
        match &event {
            Event::Ready { aec, reference_state } => log(&format!("ready: aec {aec}, reference {reference_state}")),
            Event::SpeechStart { t_ms, .. } => log(&format!("speech start at {t_ms} ms")),
            Event::SpeechEnd {
                voiced_ms, audio_ms, ..
            } => log(&format!("speech end: {voiced_ms} ms voiced, {audio_ms} ms audio")),
            Event::Error { kind, detail } => log(&format!("helper error: {kind}: {detail}")),
            Event::Notice { kind, detail, .. } if kind == "stt_fallback" => log(&format!("stt fallback: {detail}")),
            Event::Notice { kind, detail, .. } => log(&format!("helper notice: {kind}: {detail}")),
            Event::Device { event, name } => log(&format!("device {event}: {name}")),
            Event::BargeConfirm { onset_ms, .. } => log(&format!("barge-in confirmed (onset {onset_ms} ms)")),
            _ => {}
        }
        let now = Instant::now();
        let mut acts = Vec::new();
        match event {
            // A level is a recording's, and comes in its `dictation` event.
            Event::Ready { .. } | Event::ProbeResult { .. } | Event::Level { .. } => {}
            Event::Dictation { event } => self.dictated(*event),
            Event::SpeechStart { t_ms, utt } => {
                if let Some(utt) = utt {
                    self.questions.begin(utt, t_ms, self.talk.sounding());
                }
                self.talk.speech_start(now);
            }
            Event::SpeechEnd { voiced_ms, .. } => {
                self.speech_end = Some(now);
                self.talk.speech_end(voiced_ms, now, &mut acts);
            }
            Event::BargeConfirm { .. } => {
                self.talk.barge(now, &mut acts);
            }
            Event::Speaking {
                generation,
                audio_ms,
                word_ends_ms,
                ..
            } => self.talk.speaking(generation, audio_ms, word_ends_ms, now, &mut acts),
            Event::Played {
                generation,
                t_ms,
                reason,
            } => {
                self.talk.played(generation, &reason, now, &mut acts);
                self.questions.rebase(approvals::clock_ms(), t_ms);
                self.questions.played(generation, reason == "done");
            }
            Event::Device { event, name } => match event.as_str() {
                "output_lost" => self.link.show(SpeechEvent::OutputLost(name)),
                "output_restored" => self.link.show(SpeechEvent::OutputBack),
                "lost" => self.link.notice(DEVICE_LOST),
                _ => {}
            },
            Event::Transcript {
                kind,
                text,
                voiced_ms,
                alone_ms,
                faint,
                utt,
            } => {
                if kind == "partial" {
                    self.talk.partial(&text, &mut acts);
                } else {
                    if let Some(end) = self.speech_end {
                        log(&format!(
                            "stt answer {} ms after the end of speech ({} chars)",
                            end.elapsed().as_millis(),
                            text.chars().count()
                        ));
                    }
                    // Without its length nothing is held against the text.
                    let voiced = voiced_ms.unwrap_or(u64::MAX);
                    match self.questions.final_of(utt) {
                        // It began while a question was on screen: the question takes it, the agent does not.
                        Some(begun) if self.questions.in_window(begun.at) => {
                            // what began over the reply, or was heard back with its words, is low confidence
                            let begun = approvals::Begun {
                                over_speech: begun.over_speech || alone_ms.is_some(),
                                ..begun
                            };
                            self.answer(&text, begun, faint, now, &mut acts);
                        }
                        // A final whose start is not known is never an answer, once a question was asked.
                        None if self.questions.windowed() => {
                            acts.push(Act::Log("dropped final: no known start, during a question".to_owned()));
                        }
                        _ => self.talk.heard(
                            &text,
                            Voiced {
                                ms: voiced,
                                alone_ms,
                                faint,
                            },
                            now,
                            &mut acts,
                        ),
                    }
                }
            }
            Event::Notice { kind, detail, utt } => self.helper_notice(&kind, detail, utt, now, &mut acts),
            Event::Error { kind, .. } => return self.error(&kind),
        }
        self.run(acts);
        false
    }

    /// What the helper reports besides the words and the playback.
    fn helper_notice(&mut self, kind: &str, detail: String, utt: Option<u64>, now: Instant, acts: &mut Vec<Act>) {
        match kind {
            "push_to_talk" | "not_spoken" => self.link.notice(&detail),
            "not_words" => {
                if let Some(utt) = utt {
                    self.questions.no_words(utt);
                }
                self.talk.not_words(now, acts);
            }
            "other_audio" => {
                if let Some(utt) = utt {
                    self.questions.no_words(utt);
                }
                self.talk.not_words(now, acts);
                self.link.notice(OTHER_AUDIO);
            }
            "phrase_ready" => self.talk.phrase_ready(detail),
            "stt_up" | "mic_back" => self.link.show(SpeechEvent::Recovered),
            "half_duplex" => {
                self.talk.open_mic(false);
                self.link.show(SpeechEvent::Note(detail));
            }
            // With the mic closed over the replies, `half_duplex` follows.
            "output" => self.talk.open_mic(true),
            _ => {}
        }
    }

    /// Carries out a control phrase: decided from the state of the run, with no model call.
    fn control(&mut self, control: Control, now: Instant) {
        let state = self.talk.run_state(!self.link.agent.is_idle(), self.speed, now);
        let mut acts = Vec::new();
        for act in decide(control, &state) {
            match act {
                ControlAct::StopSpeech => self.talk.hush(&mut acts),
                ControlAct::AbortRun => self.link.command(AppCommand::Abort),
                // A question on screen is answered through its own path; the phrases never see one.
                ControlAct::DenyQuestion => {}
                ControlAct::Say(line) => self.talk.say_line(&line, now, &mut acts),
                ControlAct::Notice(text) => self.link.notice(&text),
                // The panel's speed chip says it, and the next sentence is heard at it.
                ControlAct::SetSpeed(quarters) => {
                    acts.extend(self.speak_at(f64::from(quarters) / 4.0, false));
                    self.link.show(SpeechEvent::Speed(panel_speed(self.speed)));
                }
                ControlAct::SetProgress(every) => {
                    self.talk.set_progress(every);
                    let said = every.map_or_else(
                        || "All right, no progress words.".to_owned(),
                        |every| format!("All right, progress every {every} seconds."),
                    );
                    self.talk.say_line(&said, now, &mut acts);
                }
            }
        }
        self.run(acts);
    }

    /// Shows the side view a navigation phrase named.
    fn open_view(&mut self, name: String) {
        // The answer is for the model's tool; a spoken phrase sees the view open.
        let (reply, _) = tokio::sync::oneshot::channel();
        let request = UiRequest::OpenView {
            name,
            by_operator: true,
            reply,
        };
        self.link.ui.send(request).ok();
    }

    /// Sends the user's words as a prompt (a steer while the agent runs).
    fn send_prompt(&mut self, text: &str) {
        let note = if self.note_queued {
            None
        } else {
            self.link.agent.read_messages(voice_note_due)
        };
        self.note_queued = true;
        let prompt = voice_prompt(note, text);
        let command = if self.link.agent.is_idle() {
            AppCommand::Prompt(prompt)
        } else {
            AppCommand::Steer(prompt)
        };
        log(&format!(
            "heard: sent as {}",
            if matches!(command, AppCommand::Prompt(_)) {
                "prompt"
            } else {
                "steer"
            }
        ));
        self.link.command(command);
    }

    /// A helper fault: its kind names the failure (the detail is the helper's and is not shown). True when voice turns off.
    fn error(&mut self, kind: &str) -> bool {
        match kind {
            // Before the first utterance it is the check at the start, and the mic goes on.
            "stt_down" if self.speech_end.is_none() => self.link.notice(TRANSCRIPTION_DOWN),
            "stt_down" => self.link.show(SpeechEvent::NotHearing(TRANSCRIPTION_WAITS.to_owned())),
            "stt_lost" => self.link.notice(TRANSCRIPTION_LOST),
            "tts_down" => self.link.notice(SPEECH_DOWN),
            "no_output" => self.link.notice(NO_SPEAKER),
            "source_stalled" => self.link.show(SpeechEvent::NotHearing(MIC_STOPPED.to_owned())),
            "no_input" => {
                self.link.show(SpeechEvent::Power(false));
                self.link.notice(NO_MIC);
                return true;
            }
            "vad_unavailable" => {
                self.link.show(SpeechEvent::Power(false));
                self.link.notice(DETECTOR_DOWN);
                return true;
            }
            _ => self.link.notice(HELPER_ERROR),
        }
        false
    }

    /// An agent event of this session: which user message the conversation is at, the reply's text, the tools and the
    /// run's end.
    fn agent_event(&mut self, event: &AgentEvent) {
        let now = Instant::now();
        let mut acts = Vec::new();
        match event {
            AgentEvent::AgentStart => self.talk.agent_start(&mut acts),
            AgentEvent::MessageStart { message } => match &**message {
                Message::User(user) => {
                    let text = user.content.text();
                    if without_voice_note(&text).len() < text.len() {
                        self.note_queued = false;
                    }
                    self.talk.user_message(without_voice_note(&text), now);
                }
                Message::Assistant(_) => self.talk.reply_start(),
                _ => {}
            },
            AgentEvent::MessageUpdate {
                assistant_message_event: AssistantEvent::TextDelta { delta, .. },
            } => self.talk.reply_delta(delta, now, &mut acts),
            AgentEvent::MessageEnd { message } => {
                if let Message::Assistant(assistant) = &**message {
                    self.answer_ended(assistant, now, &mut acts);
                }
            }
            AgentEvent::ToolExecutionStart { tool_name, .. } => self.talk.tool_start(tool_name, now, &mut acts),
            AgentEvent::ToolExecutionEnd { .. } => self.talk.tool_end(),
            AgentEvent::RequestWait { wait } if wait.reason != WaitReason::Unavailable => {
                self.talk.held_up(true, now, &mut acts);
            }
            AgentEvent::RequestWaitEnd { .. } => self.talk.held_up(false, now, &mut acts),
            AgentEvent::AgentEnd { messages } => {
                self.note_queued = false;
                self.talk.agent_end(failed(messages), now, &mut acts);
            }
            _ => {}
        }
        self.run(acts);
    }

    /// The agent's message ended, or broke off.
    fn answer_ended(&mut self, answer: &AssistantMessage, now: Instant, acts: &mut Vec<Act>) {
        let whole = text_of(&answer.content);
        log(&format!("answer ended ({} chars)", whole.chars().count()));
        match answer.stop_reason {
            // What was said of it so far, and its half sentence, are no answer any more.
            StopReason::Aborted => self.talk.stop_speech(now, acts),
            StopReason::Error => self.talk.reply_broke(acts),
            _ => self.talk.reply_end(&whole, now, acts),
        }
    }

    /// Stops the speech: every sentence still queued is dropped, and nothing more is said of this turn.
    fn stop_speech(&mut self) {
        let mut acts = Vec::new();
        self.talk.stop_speech(Instant::now(), &mut acts);
        self.run(acts);
    }

    /// Closes the helper: it releases its devices and exits; a helper that does not exit in time is killed.
    fn close(mut self) {
        self.dictation_ends();
        let Self { mut helper, hold, .. } = self;
        helper.send(&Command::Close);
        drop(helper.stdin);
        // The hold is released once the helper has exited and given the device back.
        reap(helper.child, true, Some(hold));
    }
}

/// Whether the run's last assistant message is an error.
fn failed(messages: &[Message]) -> bool {
    messages
        .iter()
        .rev()
        .find_map(|m| match m {
            Message::Assistant(a) => Some(a.stop_reason == StopReason::Error),
            _ => None,
        })
        .unwrap_or(false)
}

/// Waits for a helper process to exit on a thread of its own (so no zombie is left), killing it first when `kill_after` is
/// set and it has not exited within the grace period. `hold` is released only after the wait. A thread that cannot be
/// started does the same work on this thread, so the child is neither left running nor a zombie.
fn reap(child: Child, kill_after: bool, hold: Option<Arc<Hold>>) {
    let work = Arc::new(Mutex::new(Some((child, hold))));
    let worker = Arc::clone(&work);
    if let Err(error) = spawn("voice-reaper", move || {
        let Some((child, hold)) = worker.lock().unwrap_or_else(PoisonError::into_inner).take() else {
            return;
        };
        finish_child(child, kill_after);
        drop(hold);
    }) {
        log(&format!("no thread voice-reaper: {error}"));
        if let Some((child, hold)) = work.lock().unwrap_or_else(PoisonError::into_inner).take() {
            finish_child(child, kill_after);
            drop(hold);
        }
    }
}

/// How long the reaper waits for a helper to exit before it kills it: [`CLOSE_GRACE`] in steps.
const REAP_STEP: Duration = Duration::from_millis(20);
const REAP_STEPS: u128 = CLOSE_GRACE.as_millis() / REAP_STEP.as_millis();

/// Waits for `child` to exit, killing it after the grace period when `kill_after` is set.
fn finish_child(mut child: Child, kill_after: bool) {
    if kill_after {
        for _ in 0..REAP_STEPS {
            if child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(REAP_STEP);
        }
        let _ = child.kill();
    }
    let _ = child.wait();
}

/// The host's voice command (the panel's `AppCommand::Voice`).
pub(super) fn command(controls: &Controls, command: VoiceCommand) {
    match command {
        VoiceCommand::On => {
            let off_again = || controls.voice.off_again.load(Ordering::SeqCst);
            if !off_again() {
                start(controls);
            }
            // Off was pressed while the helper started.
            if off_again() {
                controls.voice.stop();
            }
        }
        VoiceCommand::Off => controls.voice.stop(),
        other => controls.voice.command(other),
    }
}

/// The app's commands, with the voice ones taken out and done at once (see [`Voice::at_once`]): the loop that applies
/// the others waits for each to end. The task ends with either end of the channel.
pub(super) fn ahead_of_the_queue(
    voice: Arc<Voice>,
    mut commands: UnboundedReceiver<AppCommand>,
) -> UnboundedReceiver<AppCommand> {
    let (tx, rest) = unbounded_channel();
    tokio::spawn(async move {
        loop {
            let command = tokio::select! {
                () = tx.closed() => return,
                command = commands.recv() => command,
            };
            let next = match command {
                None => return,
                Some(AppCommand::Voice(command)) => voice.at_once(command).map(AppCommand::Voice),
                other => other,
            };
            if let Some(command) = next {
                tx.send(command).ok();
            }
        }
    });
    rest
}

/// `speed` (`voice.speed`) as the panel shows it.
fn panel_speed(speed: f64) -> spidair_tui::voice::Speed {
    // The settings keep it within 0.75 and 2.
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "75 to 200")]
    let hundredths = (speed * 100.0).round() as u16;
    spidair_tui::voice::Speed::spoken(hundredths)
}

/// The session's name for another one that wants the microphone: its folder's.
fn session_name(controls: &Controls) -> String {
    let folder = controls.cwd();
    folder
        .file_name()
        .map_or_else(|| folder.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Voice on from the panel, the round button or the start setting: reads the settings, then starts the helper.
fn start(controls: &Controls) {
    let link = link(controls);
    match read_config(&controls.agent_dir) {
        Ok(config) => {
            controls
                .voice
                .start(link, &config, &controls.agent_dir, session_name(controls));
        }
        Err(text) => {
            link.show(SpeechEvent::Power(false));
            link.notice(&text);
        }
    }
}

/// At the session's start: whether voice is configured (both endpoints set, so the mic button shows with voice off), and
/// `voice.startWithVoice`, which turns voice on (VM-01). `before`: voice as a restart found it: it goes on,
/// muted if it was, or the screen says that it is off.
pub(super) fn start_with_voice(controls: &Controls, before: VoiceBefore) {
    let config = read_config(&controls.agent_dir);
    let configured = config
        .as_ref()
        .is_ok_and(|config| config.stt_url.is_some() && config.tts_url.is_some());
    controls.ui.send(UiRequest::VoiceConfigured(configured)).ok();
    controls.voice.set_desk(dictation::Desk {
        ui: controls.ui.clone(),
        agent_dir: controls.agent_dir.clone(),
        name: session_name(controls),
    });
    if dictation::ready(config.as_ref().ok()) {
        controls.ui.send(UiRequest::HoldReady(true)).ok();
    }
    let mut goes_on = false;
    if let VoiceBefore::On { muted } = before {
        controls.voice.muted.store(muted, Ordering::SeqCst);
        goes_on = true;
    }
    if goes_on || config.is_ok_and(|config| config.start_with_voice) {
        controls.ui.send(UiRequest::Voice(SpeechEvent::Power(true))).ok();
        start(controls);
    } else if before == VoiceBefore::Unknown && controls.agent.read_messages(voice_off_due) {
        link(controls).notice(OFF_SINCE_RESTART);
    }
}

fn link(controls: &Controls) -> Link {
    Link {
        ui: controls.ui.clone(),
        agent: controls.agent.clone(),
        commands: controls.commands.clone(),
    }
}

/// The agent's relay passes each event here (the answer's speech).
pub(super) fn agent_event(controls: &Controls, event: &AgentEvent) {
    controls.voice.agent_event(event);
}

// The stand-in for the helper is a shell script. Two attributes: clippy's `allow-unwrap-in-tests` knows `cfg(test)`, not `cfg(all(test, unix))`.
#[cfg(test)]
#[cfg(unix)]
mod tests {
    use spidair_types::ContentBlock;
    use spidair_types::Model;

    use super::*;

    /// A helper that writes the commands it gets to `got`, until its stdin ends. The shell stays (no `exec`): it holds the
    /// helper's stdout open, whose end means that the helper stopped.
    fn fake_helper(dir: &Path, got: &Path) -> Arc<Voice> {
        use std::os::unix::fs::PermissionsExt as _;
        let script = dir.join("helper.sh");
        std::fs::write(&script, format!("#!/bin/sh\ncat >> '{}'\n", got.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        Arc::new(Voice {
            helper: Some(script),
            ..Voice::default()
        })
    }

    fn test_link() -> (Link, UnboundedReceiver<UiRequest>) {
        struct Never;
        impl spidair_types::Provider for Never {
            fn stream(
                &self,
                _req: spidair_types::StreamRequest,
                _cancel: spidair_types::CancelToken,
            ) -> tokio::sync::mpsc::Receiver<AssistantEvent> {
                tokio::sync::mpsc::channel(1).1
            }
        }
        let (ui, shown) = unbounded_channel();
        let cfg = spidair_agent::AgentConfig::new(Arc::new(Never), Model::default());
        let link = Link {
            ui,
            agent: Agent::new(cfg),
            commands: unbounded_channel().0.downgrade(),
        };
        (link, shown)
    }

    fn with_services(mode: ModeSetting) -> VoiceConfig {
        VoiceConfig {
            stt_url: Some("http://127.0.0.1:1".into()),
            tts_url: Some("http://127.0.0.1:1".into()),
            mode,
            ..VoiceConfig::default()
        }
    }

    /// The commands the helpers got, once there are `count` of them; the phrases rendered ahead are not counted.
    fn commands(got: &Path, count: usize) -> Vec<String> {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let text = std::fs::read_to_string(got).unwrap_or_default();
            let sent: Vec<String> = text
                .lines()
                .filter(|l| !l.contains("prepare"))
                .map(str::to_owned)
                .collect();
            if sent.len() >= count || Instant::now() > until {
                return sent;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits until the helper was told to close: it was told everything else by then.
    fn closed(got: &Path) {
        let until = Instant::now() + Duration::from_secs(10);
        while !commands(got, 1).last().is_some_and(|l| l.contains("close")) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn texts(shown: &mut UnboundedReceiver<UiRequest>) -> String {
        let mut out = String::new();
        while let Ok(request) = shown.try_recv() {
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{request:?}\n"));
        }
        out
    }

    fn user(text: &str) -> Message {
        Message::User(spidair_types::UserMessage::new(text))
    }

    /// The operator turned a setting off in the file, and voice went on with the old one until it was turned off and on.
    #[tokio::test]
    async fn a_changed_setting_is_used_while_voice_is_on() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let voice = fake_helper(dir.path(), &got);
        let save = |mut voice: serde_json::Value| {
            voice["sttUrl"] = "http://127.0.0.1:1".into();
            voice["ttsUrl"] = "http://127.0.0.1:1".into();
            let text = serde_json::json!({ "voice": voice }).to_string();
            std::fs::write(dir.path().join("settings.json"), text).unwrap();
        };
        // The clock's own look at the file does the same: this one does not wait for it.
        let look = || {
            let mut live = voice.lock();
            let live = live.as_mut().unwrap();
            live.settings_seen = None;
            voice.follow_settings(live);
        };
        save(serde_json::json!({"bargeInWithoutCanceller": true}));
        let (link, mut shown) = test_link();
        voice.start(link, &read_config(dir.path()).unwrap(), dir.path(), "a".into());
        assert!(commands(&got, 1)[0].contains(r#""barge_in_without_canceller":true"#));
        look();
        save(serde_json::json!({"bargeInWithoutCanceller": false}));
        look();
        let sent = commands(&got, 2);
        assert!(
            sent[1].contains("configure") && sent[1].contains(r#""barge_in_without_canceller":false"#),
            "{sent:?}"
        );
        // The speed and the words of the engine are the host's: the helper's devices are left alone.
        let _ = texts(&mut shown);
        save(serde_json::json!({"speed": 1.5, "acknowledge": false}));
        look();
        assert!(texts(&mut shown).contains("Speed(Speed(150))"));
        assert_eq!(voice.lock().as_ref().map(|live| live.speed), Some(1.5));
        // A value that is refused is said, and changes nothing.
        save(serde_json::json!({"speed": 9}));
        look();
        assert!(texts(&mut shown).contains("voice.speed"));
        // The talk key mutes the mic; a setting does not open it.
        save(serde_json::json!({"speed": 1.5, "acknowledge": false, "mode": "pushToTalk"}));
        look();
        save(serde_json::json!({"speed": 1.5, "acknowledge": false}));
        look();
        let said = texts(&mut shown);
        assert!(said.contains("Muted(true)") && said.contains(STILL_MUTED), "{said}");
        voice.stop();
        let sent = commands(&got, 5);
        assert!(
            sent.len() == 5 && sent[2].contains("tempo") && sent[3].contains("mute") && sent[4].contains("close"),
            "{sent:?}"
        );
    }

    /// Voice ended and the agent went on writing `SPOKEN:` lines (the operator, 27 December).
    #[tokio::test]
    async fn the_first_typed_message_after_voice_ended_says_so_once() {
        let dir = tempfile::tempdir().unwrap();
        let voice = fake_helper(dir.path(), &dir.path().join("got"));
        let (link, _shown) = test_link();
        let agent = link.agent.clone();
        assert!(!voice.off_note_due(&agent, "typed"), "nothing was ever spoken");
        agent.replace_messages(vec![user(
            "[Voice mode. Reply with a line starting `SPOKEN:`.]\n\n[voice] hi",
        )]);
        voice.start(link, &with_services(ModeSetting::Auto), dir.path(), "a".into());
        assert!(!voice.off_note_due(&agent, "typed"), "voice is on");
        voice.stop();
        assert!(!voice.off_note_due(&agent, "[voice] from the phone"));
        assert!(voice.off_note_due(&agent, "typed"));
        assert!(!voice.off_note_due(&agent, "a second one, before the first is delivered"));
        voice.off_note_taken_back();
        assert!(voice.off_note_due(&agent, "typed again"), "it came back unsent");
        let told = format!("{VOICE_OFF_NOTE}\n\ntyped");
        agent.replace_messages(vec![user("[voice] hi"), user(&told)]);
        voice.agent_event(&AgentEvent::MessageEnd {
            message: Box::new(user(&told)),
        });
        assert!(!voice.off_note_due(&agent, "and another"), "it was told");
        agent.replace_messages(vec![user(&told), user("[voice] by phone")]);
        assert!(voice.off_note_due(&agent, "typed"), "he spoke again since");
        voice.agent_event(&AgentEvent::AgentEnd { messages: Vec::new() });
        assert!(
            voice.off_note_due(&agent, "typed"),
            "the run ended and it was not delivered"
        );
    }

    #[test]
    fn the_settings_are_looked_at_once_a_second() {
        let t = Instant::now();
        assert!(!is_due(
            t,
            t + LOOK_AT_SETTINGS.checked_sub(Duration::from_millis(1)).unwrap()
        ));
        assert!(is_due(t, t + LOOK_AT_SETTINGS));
    }

    /// The clock thread looks at the settings file while voice is on and follows a changed setting.
    #[tokio::test]
    async fn the_clock_thread_follows_a_changed_setting() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let save = |barge: bool| {
            let settings = serde_json::json!({
                "voice": {
                    "sttUrl": "http://127.0.0.1:1",
                    "ttsUrl": "http://127.0.0.1:1",
                    "bargeInWithoutCanceller": barge,
                }
            });
            std::fs::write(dir.path().join("settings.json"), settings.to_string()).unwrap();
        };
        save(true);
        let voice = fake_helper(dir.path(), &got);
        let config = read_config(dir.path()).unwrap();
        let (link, _shown) = test_link();
        voice.start(link, &config, dir.path(), "a".into());
        assert!(commands(&got, 1)[0].contains(r#""barge_in_without_canceller":true"#));
        save(false);
        let sent = commands(&got, 2);
        assert!(
            sent.len() >= 2
                && sent[1].contains("configure")
                && sent[1].contains(r#""barge_in_without_canceller":false"#),
            "{sent:?}"
        );
        voice.stop();
    }

    /// The phrases are rendered anew when they would sound different, or are wanted at last, and only then.
    #[tokio::test]
    async fn the_phrases_are_rendered_again_when_they_would_sound_different() {
        let base = with_services(ModeSetting::Auto);
        let quiet = VoiceConfig {
            acknowledge: false,
            ..base.clone()
        };
        let still_quiet = VoiceConfig {
            silence_ms: 900,
            ..quiet.clone()
        };
        let changed = |change: fn(&mut VoiceConfig)| {
            let mut config = with_services(ModeSetting::Auto);
            change(&mut config);
            config
        };
        for (what, before, after, renders) in [
            ("the voice", base.clone(), changed(|c| c.voice = "bm_george".into()), 2),
            (
                "the speed",
                base.clone(),
                changed(|c| c.speed = spidair_voice::Speed::new(1.5).unwrap()),
                // The phrases are made at 1 and played faster.
                1,
            ),
            (
                "the service",
                base.clone(),
                changed(|c| c.tts_url = Some("http://127.0.0.1:2".into())),
                2,
            ),
            ("the silence", base.clone(), changed(|c| c.silence_ms = 900), 1),
            ("words wanted", quiet.clone(), base.clone(), 1),
            ("words not wanted", base, quiet.clone(), 1),
            ("never wanted", quiet, still_quiet, 0),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let got = dir.path().join("got");
            let voice = fake_helper(dir.path(), &got);
            voice.start(test_link().0, &before, dir.path(), "a".into());
            let id = voice.lock().as_ref().map(|live| live.id).unwrap();
            voice.lock().as_mut().unwrap().take_over(after);
            assert!(
                voice.tick(id) && !voice.tick(id + 1),
                "the clock runs for the session in place"
            );
            voice.stop();
            assert!(!voice.tick(id));
            closed(&got);
            let sent = std::fs::read_to_string(&got).unwrap();
            assert_eq!(sent.matches(r#""cmd":"prepare""#).count(), renders, "{what}: {sent}");
        }
    }

    /// A restart ended voice, and neither the screen nor the agent was told.
    #[tokio::test]
    async fn after_a_restart_voice_goes_on_as_it_was_or_the_screen_says_that_it_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let settings = r#"{"voice":{"sttUrl":"http://127.0.0.1:1/stt","ttsUrl":"http://127.0.0.1:1/tts"}}"#;
        std::fs::write(dir.path().join("settings.json"), settings).unwrap();
        let agent = test_link().0.agent;
        let (mut controls, mut shown) = crate::interactive::tests::controls(agent.clone(), Vec::new());
        controls.agent_dir = dir.path().to_path_buf();
        controls.voice = fake_helper(dir.path(), &got);
        assert_eq!(controls.voice.carried(), None, "off: nothing to take along");

        start_with_voice(&controls, VoiceBefore::Off);
        start_with_voice(&controls, VoiceBefore::Unknown);
        assert!(!texts(&mut shown).contains("Notice"), "nothing was spoken");
        agent.replace_messages(vec![user("[voice] hi")]);
        start_with_voice(&controls, VoiceBefore::Off);
        assert!(!texts(&mut shown).contains("Notice"), "no restart");
        start_with_voice(&controls, VoiceBefore::Unknown);
        assert!(texts(&mut shown).contains(OFF_SINCE_RESTART));
        assert!(!got.exists());

        start_with_voice(&controls, VoiceBefore::On { muted: true });
        let said = texts(&mut shown);
        assert!(said.contains("Power(true)") && said.contains("Muted(true)"), "{said}");
        assert_eq!(controls.voice.carried(), Some(serde_json::json!({"muted": true})));
        let sent = commands(&got, 2);
        assert!(sent[0].contains("open") && sent[1].contains("mute"), "{sent:?}");
        controls.voice.stop();
    }

    /// The panel said "Muted" and the new helper listened: what was said in the room became a prompt.
    #[tokio::test]
    async fn a_mute_outlives_voice_off_and_on() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let voice = fake_helper(dir.path(), &got);
        let config = with_services(ModeSetting::Auto);
        voice.start(test_link().0, &config, dir.path(), "a".into());
        voice.command(VoiceCommand::Mute(true));
        voice.stop();
        assert_eq!(commands(&got, 3).len(), 3, "open, mute, close");
        let (link, mut shown) = test_link();
        voice.start(link, &config, dir.path(), "a".into());
        let sent = commands(&got, 5);
        assert!(
            sent[3].contains("open") && sent[4].contains("mute") && sent[4].contains("true"),
            "{sent:?}"
        );
        assert!(texts(&mut shown).contains("Muted(true)"));
        voice.stop();
    }

    /// The sign stayed on "Listening" for good otherwise: nobody was left to end the recording.
    #[tokio::test]
    async fn a_helper_that_crashes_while_the_key_is_held_ends_the_recording_and_voice() {
        use spidair_tui::voice::hold::Ask;
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("crashes.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\nwhile read -r l; do case $l in *dictate*) exit 1;; esac; done\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let voice = Arc::new(Voice {
            helper: Some(script),
            ..Voice::default()
        });
        let (link, mut shown) = test_link();
        voice.start(link, &with_services(ModeSetting::Auto), dir.path(), "a".into());
        voice.hold(Ask::Start(4));
        let mut all = String::new();
        let until = Instant::now() + Duration::from_secs(10);
        while !(all.contains("id: 4") && all.contains(HELPER_STOPPED)) && Instant::now() < until {
            all += &texts(&mut shown);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(all.contains("id: 4") && all.contains(HELPER_STOPPED), "{all}");
        assert!(all.contains("Power(false)") && voice.lock().is_none(), "{all}");
    }

    /// The words of hold to speak go into the prompt with voice on too, and no second helper is started for them.
    #[tokio::test]
    async fn with_voice_on_hold_to_speak_uses_the_helper_that_listens_and_nothing_is_sent() {
        use spidair_tui::voice::hold::Ask;
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let voice = fake_helper(dir.path(), &got);
        let (link, mut shown) = test_link();
        let (tx, mut asked) = unbounded_channel();
        let link = Link {
            commands: tx.downgrade(),
            ..link
        };
        voice.start(link, &with_services(ModeSetting::Auto), dir.path(), "a".into());
        let id = voice.lock().as_ref().unwrap().id;
        let says = |event| {
            let event = Box::new(event);
            voice.helper_event(id, Event::Dictation { event });
        };
        let words = |text: &str| Event::Transcript {
            kind: "final".into(),
            text: text.into(),
            voiced_ms: Some(900),
            alone_ms: None,
            faint: false,
            utt: None,
        };
        voice.hold(Ask::Finish);
        voice.hold(Ask::Start(1));
        says(Event::Level { level: 9, ms: 64 });
        voice.hold(Ask::Finish);
        says(words("check the pods"));
        says(words("twice"));
        voice.hold(Ask::Start(2));
        voice.hold(Ask::Cancel);
        says(words("thrown away"));
        voice.hold(Ask::Start(3));
        let sent = commands(&got, 6);
        let wanted = [
            "open",
            "\"down\":true",
            "\"down\":false",
            "\"down\":true",
            "discard",
            "\"down\":true",
        ];
        assert_eq!(sent.len(), wanted.len(), "{sent:?}");
        assert!(
            sent.iter().zip(wanted).all(|(line, part)| line.contains(part)),
            "{sent:?}"
        );
        let before = texts(&mut shown);
        assert!(
            before.contains("ms: 64") && before.contains("Done(\"check the pods\")"),
            "{before}"
        );
        assert!(!before.contains("twice") && !before.contains("thrown away"), "{before}");
        assert!(asked.try_recv().is_err(), "nothing goes to the agent");
        voice.stop();
        let after = texts(&mut shown);
        assert!(
            after.contains("Voice mode was turned off"),
            "the sign does not stay: {after}"
        );
    }

    #[tokio::test]
    async fn push_to_talk_starts_muted_and_says_which_key_talks() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let voice = fake_helper(dir.path(), &got);
        let (link, mut shown) = test_link();
        voice.start(link, &with_services(ModeSetting::PushToTalk), dir.path(), "a".into());
        let sent = commands(&got, 2);
        assert!(sent[0].contains("open_mic") && sent[1].contains("mute"), "{sent:?}");
        let shown = texts(&mut shown);
        assert!(shown.contains("Muted(true)") && shown.contains("alt+u"), "{shown}");
        voice.stop();
    }

    /// Two sessions with voice on both acted on one sentence.
    #[tokio::test]
    async fn one_session_of_the_machine_has_the_microphone() {
        let dir = tempfile::tempdir().unwrap();
        let mut other = Process::new("sleep").arg("60").spawn().unwrap();
        let owner = OwnerFile::new(dir.path().join("voice-owner.json"));
        let now = spidair_types::ids::now_ms();
        let them = Owner {
            session_id: "them".into(),
            name: "cluster".into(),
            pid: other.id(),
            heartbeat_ms: now,
            yields: false,
        };
        assert_eq!(owner.claim(&them, now, |_| true).unwrap(), Claim::Taken);
        let got = dir.path().join("got");
        let voice = fake_helper(dir.path(), &got);
        let (link, mut shown) = test_link();
        voice.start(link, &with_services(ModeSetting::Auto), dir.path(), "a".into());
        let said = texts(&mut shown);
        assert!(
            said.contains("Power(false)") && said.contains("another session (cluster)"),
            "{said}"
        );
        assert!(!got.exists(), "no second helper listens");

        owner.release("them").unwrap();
        voice.start(test_link().0, &with_services(ModeSetting::Auto), dir.path(), "a".into());
        assert_eq!(owner.holder().unwrap().unwrap().name, "a");
        voice.stop();
        wait_owner_free(&owner);
        assert_eq!(owner.holder().unwrap(), None, "voice off gives it back");
        other.kill().unwrap();
        other.wait().unwrap();
    }

    /// Waits until the microphone hold is given back: the close releases it after the helper has exited.
    fn wait_owner_free(owner: &OwnerFile) {
        let begun = Instant::now();
        while owner.holder().unwrap().is_some() {
            assert!(
                begun.elapsed() < Duration::from_secs(10),
                "the microphone hold is not released"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Another process of this machine that has voice too: the holder it is in the owner file, and its process.
    fn other_session() -> (Owner, Child) {
        let process = Process::new("sleep").arg("60").spawn().unwrap();
        let them = Owner {
            session_id: "them".into(),
            name: "cluster".into(),
            pid: process.id(),
            heartbeat_ms: spidair_types::ids::now_ms(),
            yields: false,
        };
        (them, process)
    }

    /// The panel's own way: the helper listens or not as the panel says, over voice off and on.
    #[tokio::test]
    async fn the_helper_is_told_what_the_panel_shows() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let settings = r#"{"voice":{"sttUrl":"http://127.0.0.1:1/stt","ttsUrl":"http://127.0.0.1:1/tts"}}"#;
        std::fs::write(dir.path().join("settings.json"), settings).unwrap();
        let (mut controls, _shown) = crate::interactive::tests::controls(test_link().0.agent, Vec::new());
        controls.agent_dir = dir.path().to_path_buf();
        controls.voice = fake_helper(dir.path(), &got);
        let owner = OwnerFile::new(dir.path().join("voice-owner.json"));

        command(&controls, VoiceCommand::On);
        assert_eq!(
            owner.holder().unwrap().unwrap().name,
            "nowhere",
            "named after its folder"
        );
        command(&controls, VoiceCommand::Mute(true));
        command(&controls, VoiceCommand::Off);
        assert_eq!(commands(&got, 3).len(), 3);
        command(&controls, VoiceCommand::On);
        assert_eq!(commands(&got, 5).len(), 5);
        command(&controls, VoiceCommand::Mute(false));
        command(&controls, VoiceCommand::Off);
        assert_eq!(commands(&got, 7).len(), 7);
        command(&controls, VoiceCommand::On);
        command(&controls, VoiceCommand::Off);

        let told: Vec<String> = commands(&got, 9)
            .iter()
            .map(|line| {
                let line: serde_json::Value = serde_json::from_str(line).unwrap();
                format!("{} {}", line["cmd"].as_str().unwrap(), line["on"])
            })
            .collect();
        let first = ["open null", "mute true", "close null"];
        let still_muted = ["open null", "mute true", "mute false", "close null"];
        let listening = ["open null", "close null"];
        assert_eq!(told, [&first[..], &still_muted, &listening].concat());
        assert!(
            std::fs::read_to_string(&got)
                .unwrap()
                .contains("http://127.0.0.1:1/stt")
        );
    }

    /// `/compact` holds the command loop for minutes: a mute pressed meanwhile waited behind it, and the room was heard.
    #[tokio::test]
    async fn a_mute_and_an_off_do_not_wait_for_the_commands_before_them() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let voice = fake_helper(dir.path(), &got);
        let config = with_services(ModeSetting::Auto);
        voice.start(test_link().0, &config, dir.path(), "a".into());
        let (press, pressed) = unbounded_channel();
        // Nobody takes a command from the queue: the loop is at its compaction.
        let mut queue = ahead_of_the_queue(Arc::clone(&voice), pressed);
        press.send(AppCommand::Compact).unwrap();
        press.send(AppCommand::Voice(VoiceCommand::Mute(true))).unwrap();
        press.send(AppCommand::Voice(VoiceCommand::Off)).unwrap();
        let told = tokio::task::spawn_blocking({
            let got = got.clone();
            move || commands(&got, 3)
        });
        let told = told.await.unwrap();
        assert!(told[1].contains("mute") && told[2].contains("close"), "{told:?}");
        assert!(voice.lock().is_none(), "voice is off");
        drop(press);
        assert_eq!(queue.recv().await, Some(AppCommand::Compact));
        assert_eq!(queue.recv().await, None, "the voice commands were taken out");
    }

    /// Presses `presses` one after the other, then applies what is left of them in the queue, as the command loop does.
    async fn turn(
        presses: &[VoiceCommand],
        press: &UnboundedSender<AppCommand>,
        queue: &mut UnboundedReceiver<AppCommand>,
        controls: &Controls,
    ) {
        let all = presses.iter().map(|pressed| AppCommand::Voice(*pressed));
        // The one after them has passed them all.
        for pressed in all.chain([AppCommand::Quit]) {
            press.send(pressed).unwrap();
        }
        while let Some(AppCommand::Voice(taken)) = queue.recv().await {
            assert_eq!(taken, VoiceCommand::On, "only an on takes its turn");
            command(controls, taken);
        }
    }

    /// The helper was told of the mute before a key changed it, and no session was in place to pass that on.
    #[tokio::test]
    async fn a_mute_pressed_while_the_helper_starts_reaches_it() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let voice = fake_helper(dir.path(), &got);
        voice.start(test_link().0, &with_services(ModeSetting::Auto), dir.path(), "a".into());
        for (told, sent) in [(true, 2), (true, 3), (false, 3)] {
            let live = voice.lock().take().unwrap();
            voice.put_in_place(live, told);
            // Not muted: a helper told so is told again, one that was not is left alone.
            assert_eq!(commands(&got, sent).len(), sent);
        }
        voice.stop();
        assert_eq!(commands(&got, 4).len(), 4);
    }

    /// Voice on waits its turn, since it reads the settings a command before it may save. An off pressed after it is done
    /// first, and the on must not undo it.
    #[tokio::test]
    async fn an_on_that_was_turned_off_again_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let settings = r#"{"voice":{"sttUrl":"http://127.0.0.1:1/stt","ttsUrl":"http://127.0.0.1:1/tts"}}"#;
        std::fs::write(dir.path().join("settings.json"), settings).unwrap();
        let (mut controls, _shown) = crate::interactive::tests::controls(test_link().0.agent, Vec::new());
        controls.agent_dir = dir.path().to_path_buf();
        controls.voice = fake_helper(dir.path(), &got);
        let (press, pressed) = unbounded_channel();
        let mut queue = ahead_of_the_queue(Arc::clone(&controls.voice), pressed);
        turn(&[VoiceCommand::On, VoiceCommand::Off], &press, &mut queue, &controls).await;
        assert!(
            controls.voice.lock().is_none() && !got.exists(),
            "no helper was started"
        );
        turn(&[VoiceCommand::On], &press, &mut queue, &controls).await;
        assert!(controls.voice.lock().is_some(), "an on after that starts it");
        controls.voice.stop();
    }

    /// The task between the app and the command loop ends with the loop.
    #[tokio::test]
    async fn the_channel_of_the_app_closes_when_the_loop_has_ended() {
        let (press, pressed) = unbounded_channel::<AppCommand>();
        let queue = ahead_of_the_queue(Arc::default(), pressed);
        drop(queue);
        tokio::time::timeout(Duration::from_secs(5), press.closed())
            .await
            .unwrap();
    }

    /// The panel showed 1x whatever the setting was, until a speed was picked in it.
    #[tokio::test]
    async fn the_panel_is_told_the_speed_of_the_setting() {
        let dir = tempfile::tempdir().unwrap();
        let voice = fake_helper(dir.path(), &dir.path().join("got"));
        let config = VoiceConfig {
            speed: spidair_voice::Speed::new(1.15).unwrap(),
            ..with_services(ModeSetting::Auto)
        };
        let (link, mut shown) = test_link();
        voice.start(link, &config, dir.path(), "a".into());
        assert!(texts(&mut shown).contains("Speed(Speed(115))"));
        voice.stop();
    }

    /// The spoken question's answer as far as it came: a whole sentence, and the start of the next.
    fn half_an_answer(voice: &Voice) {
        let user = Message::User(spidair_types::UserMessage::new("[voice] what is it?"));
        voice.agent_event(&AgentEvent::MessageStart {
            message: Box::new(user),
        });
        voice.agent_event(&AgentEvent::AgentStart);
        voice.agent_event(&AgentEvent::MessageStart {
            message: Box::new(Message::Assistant(AssistantMessage::default())),
        });
        voice.agent_event(&AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::TextDelta {
                content_index: 0,
                delta: "This is the first sentence. And this one is cut".into(),
            },
        });
    }

    fn ends(voice: &Voice, stop_reason: StopReason) {
        voice.agent_event(&AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::text("This is the first sentence. And this one is cut")],
                stop_reason,
                ..AssistantMessage::default()
            })),
        });
    }

    /// What the helper was told of an answer that ended for `stop_reason`, as `speak` and `stop` and what is spoken.
    fn told_of_an_answer(stop_reason: Option<StopReason>) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let voice = fake_helper(dir.path(), &got);
        voice.start(test_link().0, &with_services(ModeSetting::Auto), dir.path(), "a".into());
        half_an_answer(&voice);
        match stop_reason {
            Some(reason) => ends(&voice, reason),
            None => voice.run_aborted(),
        }
        voice.stop();
        closed(&got);
        let told = commands(&got, 1).into_iter().map(|line| {
            let line: serde_json::Value = serde_json::from_str(&line).unwrap();
            format!(
                "{} {}",
                line["cmd"].as_str().unwrap(),
                line["text"].as_str().unwrap_or("")
            )
        });
        told.filter(|l| l.starts_with("speak") || l.starts_with("stop"))
            .collect()
    }

    /// After Esc the voice read on: the sentences that waited, and the half one at the cut.
    #[tokio::test]
    async fn a_stopped_run_stops_the_voice_and_a_failed_one_says_no_half_sentence() {
        let first = "speak This is the first sentence.".to_owned();
        let half = "speak And this one is cut".to_owned();
        let whole = told_of_an_answer(Some(StopReason::Stop));
        assert_eq!(whole, [first.clone(), half], "a message that ended is said to its end");
        for stopped in [Some(StopReason::Aborted), None] {
            let told = told_of_an_answer(stopped);
            assert_eq!(told[0], first, "{told:?}");
            assert!(told.len() == 2 && told[1].starts_with("stop"), "{told:?}");
        }
        assert_eq!(told_of_an_answer(Some(StopReason::Error)), [first]);
    }

    /// Operator, 28 December 2026: a reply that is read for minutes stops at the mic key. A mute while the agent still works
    /// is no stop: the answer is read when it comes.
    #[tokio::test]
    async fn the_mic_key_ends_a_reply_that_is_read_out() {
        let mute = |voice: &Voice| voice.command(VoiceCommand::Mute(true));
        let unmute = |voice: &Voice| voice.command(VoiceCommand::Mute(false));
        let ends = |voice: &Voice| ends(voice, StopReason::Stop);
        assert_eq!(told_of(&[&half_an_answer, &mute, &ends]), ["speak", "mute", "stop"]);
        assert_eq!(told_of(&[&half_an_answer, &unmute, &ends]), ["speak", "mute", "stop"]);
        assert_eq!(told_of(&[&mute, &half_an_answer, &ends]), ["mute", "speak", "speak"]);
    }

    /// The commands the helper got while `steps` were done, by name.
    fn told_of(steps: &[&dyn Fn(&Voice)]) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let voice = fake_helper(dir.path(), &got);
        voice.start(test_link().0, &with_services(ModeSetting::Auto), dir.path(), "a".into());
        for step in steps {
            step(&voice);
        }
        voice.stop();
        closed(&got);
        let names = commands(&got, 1).into_iter().map(|line| {
            let line: serde_json::Value = serde_json::from_str(&line).unwrap();
            line["cmd"].as_str().unwrap().to_owned()
        });
        names.filter(|name| name != "open" && name != "close").collect()
    }

    /// A speed picked in the panel goes to the helper for what plays: no sentence is asked for again.
    #[tokio::test]
    async fn a_speed_picked_while_a_reply_is_read_is_used_for_what_was_not_heard_yet() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let voice = fake_helper(dir.path(), &got);
        voice.start(test_link().0, &with_services(ModeSetting::Auto), dir.path(), "a".into());
        half_an_answer(&voice);
        voice.command(VoiceCommand::Speed(spidair_tui::voice::Speed::spoken(150)));
        voice.stop();
        closed(&got);
        let told: Vec<String> = commands(&got, 4)
            .iter()
            .map(|line| {
                let line: serde_json::Value = serde_json::from_str(line).unwrap();
                format!("{} {} {}", line["cmd"].as_str().unwrap(), line["gen"], line["speed"])
            })
            .collect();
        assert_eq!(
            told,
            ["open null null", "speak 1 1.0", "tempo null 1.5", "close null null"]
        );
    }

    /// The hold is renewed: a session that listens for longer than the 20 s of a heartbeat keeps the microphone.
    #[tokio::test]
    async fn a_session_that_listens_keeps_the_others_out() {
        let dir = tempfile::tempdir().unwrap();
        let voice = fake_helper(dir.path(), &dir.path().join("got"));
        voice.start(test_link().0, &with_services(ModeSetting::Auto), dir.path(), "a".into());
        let owner = OwnerFile::new(dir.path().join("voice-owner.json"));
        let (them, mut other) = other_session();
        let refused = Claim::Refused { owner: "a".into() };
        let alive = |holder: &Owner| pid_alive(holder.pid);
        assert_eq!(
            owner.claim(&them, spidair_types::ids::now_ms(), alive).unwrap(),
            refused
        );

        let since = owner.holder().unwrap().unwrap().heartbeat_ms;
        let until = Instant::now() + Hold::BEAT * 4;
        while owner.holder().unwrap().unwrap().heartbeat_ms == since && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        let later = since + spidair_voice::owner::STALE_HEARTBEAT_MS + 1;
        assert_eq!(owner.claim(&them, later, alive).unwrap(), refused);
        voice.stop();
        other.kill().unwrap();
        other.wait().unwrap();
    }

    /// A machine that slept: its hold was too old and another session took the microphone. Both would listen.
    #[tokio::test]
    async fn a_session_that_lost_the_microphone_stops_listening() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let voice = fake_helper(dir.path(), &got);
        let (link, mut shown) = test_link();
        voice.start(link, &with_services(ModeSetting::Auto), dir.path(), "a".into());
        let owner = OwnerFile::new(dir.path().join("voice-owner.json"));
        let (them, mut other) = other_session();
        assert_eq!(owner.claim(&them, them.heartbeat_ms, |_| false).unwrap(), Claim::Taken);

        let until = Instant::now() + Hold::BEAT * 3;
        while voice.lock().is_some() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        let said = texts(&mut shown);
        assert!(
            said.contains("Power(false)") && said.contains("another session (cluster)"),
            "{said}"
        );
        assert!(commands(&got, 2)[1].contains("close"), "the helper no longer listens");
        assert_eq!(owner.holder().unwrap(), Some(them), "the microphone stays theirs");
        other.kill().unwrap();
        other.wait().unwrap();
    }

    /// A crash or a restart leaves the holder in the file, with a heartbeat of a moment ago.
    #[tokio::test]
    async fn a_holder_that_is_gone_does_not_keep_the_microphone() {
        let dir = tempfile::tempdir().unwrap();
        let voice = fake_helper(dir.path(), &dir.path().join("got"));
        let owner = OwnerFile::new(dir.path().join("voice-owner.json"));
        let (crashed, mut other) = other_session();
        other.kill().unwrap();
        other.wait().unwrap();
        // `exec` keeps the pid: the session before the restart had this one.
        let restarted = Owner {
            pid: std::process::id(),
            ..crashed.clone()
        };
        // Without /proc only the age of the heartbeat tells a crash.
        let gone = if cfg!(target_os = "linux") {
            vec![restarted, crashed]
        } else {
            vec![restarted]
        };
        for before in gone {
            assert_eq!(
                owner.claim(&before, before.heartbeat_ms, |_| true).unwrap(),
                Claim::Taken
            );
            voice.start(test_link().0, &with_services(ModeSetting::Auto), dir.path(), "a".into());
            assert_eq!(owner.holder().unwrap().unwrap().name, "a");
            voice.stop();
            wait_owner_free(&owner);
        }
    }
}
