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
use spidair_types::{AgentEvent, AssistantEvent, Message, StopReason, VOICE_NOTE, WaitReason, without_voice_note};
use spidair_voice::ack::all_phrases;
use spidair_voice::config::{ModeSetting, VoiceConfig};
use spidair_voice::owner::{Claim, Owner, OwnerFile, pid_alive};
use spidair_voice::protocol::{Command, Event, Open, command_line, decode_event};
use tokio::sync::mpsc::{UnboundedSender, WeakUnboundedSender};

use self::talk::{Act, Manners, Talk, voice_prompt};
use super::Controls;

#[cfg(test)]
mod config_tests;
mod talk;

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

/// The notices the host shows (the strip's texts; the failures name no transcript or answer text).
const NO_ENDPOINTS: &str = "Voice needs voice.sttUrl and voice.ttsUrl in settings.json";
const NO_HELPER: &str = "The voice helper spidair-voice-io is not next to spidair";
const SPEECH_DOWN: &str = "Speech is off: the speech service did not answer; text answers continue";
const NO_MIC: &str = "No microphone found: voice is off";
const NO_SPEAKER: &str = "No speaker found: answers stay as text";
const DEVICE_LOST: &str = "The audio device was lost: the default is used";
const HELPER_ERROR: &str = "The voice helper reported an error";
/// Push to talk without a key of its own: the mute key does it.
const PUSH_TO_TALK: &str = "Push to talk: the mic starts muted; alt+u opens and closes it";
const DETECTOR_DOWN: &str = "The speech detector did not load: voice is off";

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

/// This session's hold on the microphone, given back when it is dropped.
struct Hold {
    file: OwnerFile,
    me: Owner,
}

impl Hold {
    /// How often the hold is renewed: well inside the 20 s after which it counts as abandoned.
    const BEAT: Duration = Duration::from_secs(5);

    /// Takes the microphone for the session named `name`; `Err` is the notice that names who has it.
    fn take(agent_dir: &Path, name: String, id: u64) -> Result<Self, String> {
        let pid = std::process::id();
        let hold = Self {
            file: OwnerFile::new(agent_dir.join("voice-owner.json")),
            me: Owner {
                session_id: format!("{pid}-{id}"),
                name,
                pid,
                heartbeat_ms: 0,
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
            Ok(Claim::Refused { owner }) => Err(format!(
                "Voice is on in another session ({owner}): turn it off there first"
            )),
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
    /// `voice.acknowledge`: the engine's phrases are rendered ahead only when it may say them.
    acknowledge: bool,
    /// The microphone is this session's for as long as the helper runs.
    hold: Arc<Hold>,
}

/// The voice runtime of the session. Holds nothing while voice is off.
#[derive(Default)]
pub(crate) struct Voice {
    live: Mutex<Option<Live>>,
    next_id: AtomicU64,
    /// The mic is muted. It outlives a helper: a new one listens until it is told, and the panel goes on saying "Muted".
    muted: AtomicBool,
    /// The helper to start instead of the installed one.
    helper: Option<PathBuf>,
}

impl Voice {
    /// Renews the hold on the microphone while voice session `id` runs. A machine that slept may have lost it to another
    /// session: this one then stops listening.
    fn keep(self: &Arc<Self>, id: u64, hold: &Arc<Hold>) {
        let (voice, hold) = (Arc::downgrade(self), Arc::downgrade(hold));
        std::thread::spawn(move || {
            // `None` once the session is over and its hold is gone.
            let renewed = || {
                std::thread::sleep(Hold::BEAT);
                hold.upgrade().map(|hold| hold.renew())
            };
            let ended = std::iter::repeat_with(renewed).find(|renewed| !matches!(renewed, Some(Ok(()))));
            if let (Some(Some(Err(notice))), Some(voice)) = (ended, voice.upgrade()) {
                voice.end(id, &notice);
            }
        });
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
        // The helper of before gives the microphone back first.
        self.stop();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let hold = match Hold::take(agent_dir, name, id) {
            Ok(hold) => Arc::new(hold),
            Err(notice) => {
                link.show(SpeechEvent::Power(false));
                link.notice(&notice);
                return;
            }
        };
        let mut helper_process = Process::new(&path);
        helper_process
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // A group of its own: a terminal that closes hangs up this process and not the helper, which then sees its input
        // end and unloads the echo canceller (found 2026-12-24: the module stayed loaded after the terminal closed).
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut helper_process, 0);
        let spawned = helper_process.spawn();
        let Ok(mut child) = spawned else {
            link.show(SpeechEvent::Power(false));
            link.notice(NO_HELPER);
            return;
        };
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            reap(child, false);
            link.show(SpeechEvent::Power(false));
            link.notice(NO_HELPER);
            return;
        };
        log(&format!("helper started (pid {}, mode {:?})", child.id(), config.mode));
        let mut helper = Helper { child, stdin };
        helper.send(&Command::Open(open_of(config, stt_url, tts_url)));
        if config.mode == ModeSetting::PushToTalk {
            self.muted.store(true, Ordering::SeqCst);
            link.show(SpeechEvent::Note(PUSH_TO_TALK.to_owned()));
        }
        let muted = self.muted.load(Ordering::SeqCst);
        if muted {
            helper.send(&Command::Mute { on: true });
        }
        link.show(SpeechEvent::Muted(muted));
        let mut live = Live {
            id,
            helper,
            link,
            voice: config.voice.clone(),
            speed: config.speed.get(),
            talk: Talk::new(Manners {
                acknowledge: config.acknowledge,
                progress_every: Duration::from_secs(u64::from(config.spoken_progress_sec)),
            }),
            speech_end: None,
            note_queued: false,
            acknowledge: config.acknowledge,
            hold: Arc::clone(&hold),
        };
        live.prepare_phrases();
        let previous = self.lock().replace(live);
        self.keep(id, &hold);
        if let Some(previous) = previous {
            previous.close();
        }
        let voice = Arc::clone(self);
        std::thread::spawn(move || read_events(stdout, id, &voice));
        let voice = Arc::clone(self);
        std::thread::spawn(move || {
            while voice.tick(id) {
                std::thread::sleep(TICK);
            }
        });
    }

    /// Puts the clock to the session `id`; false once it is gone.
    fn tick(&self, id: u64) -> bool {
        let mut guard = self.lock();
        let Some(live) = guard.as_mut().filter(|live| live.id == id) else {
            return false;
        };
        let mut acts = Vec::new();
        live.talk.tick(Instant::now(), &mut acts);
        live.run(acts);
        true
    }

    /// A prompt, follow-up or steer the user typed (a spoken one is told by its tag).
    pub(crate) fn typed(&self, text: &str) {
        if let Some(live) = self.lock().as_mut() {
            live.talk.typed(text);
        }
    }

    /// Voice off: the helper is closed and nothing of the session remains.
    fn stop(&self) {
        let live = self.lock().take();
        if let Some(live) = live {
            live.close();
        }
    }

    /// A command of the panel while voice is on.
    fn command(&self, command: VoiceCommand) {
        if let VoiceCommand::Mute(on) = command {
            self.muted.store(on, Ordering::SeqCst);
        }
        let mut guard = self.lock();
        let Some(live) = guard.as_mut() else { return };
        match command {
            VoiceCommand::On | VoiceCommand::Off => {}
            VoiceCommand::Mute(on) => live.helper.send(&Command::Mute { on }),
            VoiceCommand::Stop => live.stop_speech(),
            VoiceCommand::Speed(speed) => {
                live.speed = f64::from(speed.hundredths()) / 100.0;
                live.prepare_phrases();
            }
        }
    }

    /// An event of the agent's relay: the start and the streamed text of each assistant message (the answer).
    pub(crate) fn agent_event(&self, event: &AgentEvent) {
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
        if live.apply(event)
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
            reap(live.helper.child, false);
        }
    }
}

/// What the helper is opened with.
fn open_of(config: &VoiceConfig, stt_url: String, tts_url: String) -> Open {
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
    /// Writes one command line. A helper that has gone is found by its reader, so a failed write is not reported here.
    fn send(&mut self, command: &Command) {
        let _ = self
            .stdin
            .write_all(command_line(command).as_bytes())
            .and_then(|()| self.stdin.flush());
    }
}

impl Live {
    /// Has the helper render the engine's own phrases, so they play without a wait.
    fn prepare_phrases(&mut self) {
        if !self.acknowledge {
            return;
        }
        self.helper.send(&Command::Prepare {
            texts: all_phrases().into_iter().map(str::to_owned).collect(),
            voice: self.voice.clone(),
            speed: self.speed,
        });
    }

    /// Carries out what [`Talk`] asks.
    fn run(&mut self, acts: Vec<Act>) {
        for act in acts {
            match act {
                Act::Speak { generation, text } => self.helper.send(&Command::Speak {
                    generation,
                    text,
                    voice: self.voice.clone(),
                    speed: self.speed,
                }),
                Act::Stop { generation } => self.helper.send(&Command::Stop { generation }),
                Act::Show(event) => self.link.show(event),
                Act::Send(text) => self.send_prompt(&text),
                Act::Distrust => self.helper.send(&Command::DistrustCanceller),
                Act::Log(line) => log(&line),
            }
        }
    }

    /// Applies one helper event; true when voice must turn off (the device or the detector is gone).
    #[expect(
        clippy::excessive_nesting,
        reason = "a voice worker: the shape follows the protocol steps and the event loop"
    )]
    fn apply(&mut self, event: Event) -> bool {
        match &event {
            Event::Ready { aec, reference_state } => log(&format!("ready: aec {aec}, reference {reference_state}")),
            Event::SpeechStart { t_ms } => log(&format!("speech start at {t_ms} ms")),
            Event::SpeechEnd {
                voiced_ms, audio_ms, ..
            } => log(&format!("speech end: {voiced_ms} ms voiced, {audio_ms} ms audio")),
            Event::Error { kind, detail } => log(&format!("helper error: {kind}: {detail}")),
            Event::Notice { kind, detail } if kind == "stt_fallback" => log(&format!("stt fallback: {detail}")),
            Event::Notice { kind, detail } => log(&format!("helper notice: {kind}: {detail}")),
            Event::Device { event, name } => log(&format!("device {event}: {name}")),
            Event::BargeConfirm { onset_ms, .. } => log(&format!("barge-in confirmed (onset {onset_ms} ms)")),
            _ => {}
        }
        let now = Instant::now();
        let mut acts = Vec::new();
        match event {
            Event::Ready { .. } | Event::ProbeResult { .. } => {}
            Event::SpeechStart { .. } => self.talk.speech_start(now),
            Event::SpeechEnd { voiced_ms, .. } => {
                self.speech_end = Some(now);
                self.talk.speech_end(voiced_ms, now, &mut acts);
            }
            Event::BargeConfirm { .. } => {
                self.talk.barge(now, &mut acts);
                self.link.show(SpeechEvent::Interrupted);
            }
            Event::Speaking {
                generation,
                audio_ms,
                word_ends_ms,
                ..
            } => self.talk.speaking(generation, audio_ms, word_ends_ms, now, &mut acts),
            Event::Played { generation, reason, .. } => self.talk.played(generation, &reason, now, &mut acts),
            Event::Device { event, name } => match event.as_str() {
                "output_lost" => self.link.show(SpeechEvent::OutputLost(name)),
                "output_restored" => self.link.show(SpeechEvent::OutputBack),
                "lost" => self.link.notice(DEVICE_LOST),
                _ => {}
            },
            Event::Transcript { kind, text, voiced_ms } => {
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
                    self.talk.heard(&text, voiced_ms.unwrap_or(u64::MAX), now, &mut acts);
                }
            }
            Event::Notice { kind, detail } => match kind.as_str() {
                "push_to_talk" | "not_spoken" => self.link.notice(&detail),
                "not_words" => self.talk.not_words(&mut acts),
                "stt_up" | "mic_back" => self.link.show(SpeechEvent::Recovered),
                "half_duplex" => {
                    self.talk.canceller(false);
                    self.link.show(SpeechEvent::Note(detail));
                }
                "output" => self.talk.canceller(detail.ends_with("echo canceller on")),
                _ => {}
            },
            Event::Error { kind, .. } => return self.error(&kind),
        }
        self.run(acts);
        false
    }

    /// Sends the user's words as a prompt (a steer while the agent runs).
    fn send_prompt(&mut self, text: &str) {
        let noted = self.note_queued
            || self
                .link
                .agent
                .messages()
                .iter()
                .any(|m| matches!(m, Message::User(user) if user.content.text().starts_with(VOICE_NOTE)));
        self.note_queued = true;
        let prompt = voice_prompt(noted, text);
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
        if let Some(commands) = self.link.commands.upgrade() {
            commands.send(command).ok();
        }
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
                    let whole = text_of(&assistant.content);
                    log(&format!("answer ended ({} chars)", whole.chars().count()));
                    self.talk.reply_end(&whole, now, &mut acts);
                }
            }
            AgentEvent::ToolExecutionStart { tool_name, .. } => self.talk.tool_start(tool_name, now, &mut acts),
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

    /// Stops the speech: every sentence still queued is dropped, and nothing more is said of this turn.
    fn stop_speech(&mut self) {
        let mut acts = Vec::new();
        self.talk.stop_speech(Instant::now(), &mut acts);
        self.run(acts);
    }

    /// Closes the helper: it releases its devices and exits; a helper that does not exit in time is killed.
    fn close(self) {
        let Live { mut helper, hold, .. } = self;
        helper.send(&Command::Close);
        drop(helper.stdin);
        reap(helper.child, true);
        drop(hold);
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
/// set and it has not exited within the grace period.
fn reap(mut child: Child, kill_after: bool) {
    std::thread::spawn(move || {
        if kill_after {
            std::thread::sleep(CLOSE_GRACE);
            let _ = child.kill();
        }
        let _ = child.wait();
    });
}

/// The host's voice command (the panel's `AppCommand::Voice`).
pub(super) fn command(controls: &Controls, command: VoiceCommand) {
    match command {
        VoiceCommand::On => start(controls),
        VoiceCommand::Off => controls.voice.stop(),
        other => controls.voice.command(other),
    }
}

/// Voice on from the panel, the round button or the start setting: reads the settings, then starts the helper.
fn start(controls: &Controls) {
    let link = link(controls);
    match read_config(&controls.agent_dir) {
        Ok(config) => {
            let folder = controls.cwd();
            let name = folder
                .file_name()
                .map_or_else(|| folder.display().to_string(), |n| n.to_string_lossy().into_owned());
            controls.voice.start(link, &config, &controls.agent_dir, name);
        }
        Err(text) => {
            link.show(SpeechEvent::Power(false));
            link.notice(&text);
        }
    }
}

/// At the session's start: whether voice is configured (both endpoints set, so the mic button shows with voice off), and
/// `voice.startWithVoice`, which turns voice on (VM-01).
pub(super) fn start_with_voice(controls: &Controls) {
    let config = read_config(&controls.agent_dir);
    let configured = config
        .as_ref()
        .is_ok_and(|config| config.stt_url.is_some() && config.tts_url.is_some());
    controls.ui.send(UiRequest::VoiceConfigured(configured)).ok();
    if config.is_ok_and(|config| config.start_with_voice) {
        controls.ui.send(UiRequest::Voice(SpeechEvent::Power(true))).ok();
        start(controls);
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
    use spidair_types::Model;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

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

    fn texts(shown: &mut UnboundedReceiver<UiRequest>) -> String {
        let mut out = String::new();
        while let Ok(request) = shown.try_recv() {
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{request:?}\n"));
        }
        out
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
        assert_eq!(owner.holder().unwrap(), None, "voice off gives it back");
        other.kill().unwrap();
        other.wait().unwrap();
    }

    /// Another process of this machine that has voice too: the holder it is in the owner file, and its process.
    fn other_session() -> (Owner, Child) {
        let process = Process::new("sleep").arg("60").spawn().unwrap();
        let them = Owner {
            session_id: "them".into(),
            name: "cluster".into(),
            pid: process.id(),
            heartbeat_ms: spidair_types::ids::now_ms(),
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
        }
    }
}
