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

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command as Process, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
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
}

/// The voice runtime of the session. Holds nothing while voice is off.
#[derive(Default)]
pub(crate) struct Voice {
    live: Mutex<Option<Live>>,
    next_id: AtomicU64,
}

impl Voice {
    fn lock(&self) -> MutexGuard<'_, Option<Live>> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts the helper with `config` (voice on). A helper that cannot start turns the strip off with a notice.
    fn start(self: &Arc<Self>, link: Link, config: &VoiceConfig) {
        let (Some(stt_url), Some(tts_url)) = (config.stt_url.clone(), config.tts_url.clone()) else {
            link.show(SpeechEvent::Power(false));
            link.notice(NO_ENDPOINTS);
            return;
        };
        let Some(path) = helper_path() else {
            link.show(SpeechEvent::Power(false));
            link.notice(NO_HELPER);
            return;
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
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        log(&format!("helper started (pid {}, mode {:?})", child.id(), config.mode));
        let mut helper = Helper { child, stdin };
        let open = Open {
            device_in: config.input_device.clone(),
            device_out: config.output_device.clone(),
            mode: match config.mode {
                ModeSetting::PushToTalk => "push_to_talk".to_owned(),
                ModeSetting::Auto | ModeSetting::OpenMic => "open_mic".to_owned(),
            },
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
        };
        helper.send(&Command::Open(open));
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
        };
        live.prepare_phrases();
        let previous = self.lock().replace(live);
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
                self.talk.speech_end(voiced_ms, now);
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
            Event::Transcript { kind, text } => {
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
                    self.talk.heard(&text, now, &mut acts);
                }
            }
            Event::Notice { kind, detail } => match kind.as_str() {
                "push_to_talk" | "not_spoken" => self.link.notice(&detail),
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
            AgentEvent::AgentStart => self.talk.agent_start(),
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
        let Live { mut helper, .. } = self;
        helper.send(&Command::Close);
        drop(helper.stdin);
        reap(helper.child, true);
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
        Ok(config) => controls.voice.start(link, &config),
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
