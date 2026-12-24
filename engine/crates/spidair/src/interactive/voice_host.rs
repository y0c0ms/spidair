//! Voice mode's host side (design 4.1 to 4.3; spec VM-90 to VM-98 for the panel): the helper process `spidair-voice-io` while
//! voice is on, its events, the spoken answer and the spoken prompts. The panel keeps the screen state
//! ([`spidair_tui::voice`]); this module does the I/O. With voice off there is no helper and no thread (VM-190).
//!
//! - On (Alt+V, the round button, `voice.startWithVoice`): the helper starts with the settings as its `open`. Its JSON
//!   lines are read on a thread and mapped to the panel's events (`UiRequest::Voice`).
//! - A final transcript is a prompt: a steer while the agent runs, else a prompt, through the command channel, so the
//!   typed-prompt path applies to it.
//! - The answer: the SPOKEN block of each assistant message is parsed as it streams (`spidair_voice::answer`); each
//!   sentence goes through the speech text pass and the answer's length cut (`spidair_voice::speech`), and is sent to the
//!   helper as `speak`. The full answer stays on screen.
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
use spidair_tui::voice::status::{HELPER_STOPPED, TRANSCRIPTION_DOWN};
use spidair_tui::voice::strip::SpeechEvent;
use spidair_types::{AgentEvent, AssistantEvent, Message};
use spidair_voice::answer::SpokenParser;
use spidair_voice::config::{ModeSetting, VoiceConfig};
use spidair_voice::protocol::{Command, Event, Open, command_line, decode_event};
use spidair_voice::speech::{Cutter, first_chunks, pass, sentences};
use tokio::sync::mpsc::{UnboundedSender, WeakUnboundedSender};

use super::Controls;

/// The helper's file name (the install puts it beside spidair, as `spidair-pdf` is).
const HELPER: &str = "spidair-voice-io";
/// The environment variable that names the helper's path (tests, a build outside the install directory).
const HELPER_ENV: &str = "SPIDAIR_VOICE_IO";
/// How long a closed helper gets to exit before it is killed.
const CLOSE_GRACE: Duration = Duration::from_secs(2);

/// The notices the host shows (the strip's texts; the failures name no transcript or answer text).
const NO_ENDPOINTS: &str = "Voice needs voice.sttUrl and voice.ttsUrl in settings.json";
const NO_HELPER: &str = "The voice helper spidair-voice-io is not next to spidair";
const SPEECH_DOWN: &str = "Speech is off: the speech service did not answer; text answers continue";
const NO_MIC: &str = "No microphone found: voice is off";
const NO_SPEAKER: &str = "No speaker found: answers stay as text";
const MIC_STOPPED: &str = "The microphone stopped sending audio";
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
    VoiceConfig::from_map(&flat).map_err(|e| e.to_string())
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

/// What the agent is told about spoken messages (operator, 2026-12-21: the agent answered as if it could not hear). It
/// goes in the first spoken user message of the context, not the system prompt, so the prompt prefix stays the same (the
/// cache rule); later ones carry only [`VOICE_TAG`] (operator, 2026-12-22: the full text on every message cost tokens). A
/// context that no longer holds it (a compaction, another session) gets it again. The marker is the answer parser's
/// (`spidair_voice::answer`).
const VOICE_NOTE: &str = "[Voice mode. Messages tagged [voice], this one included, are speech the user said, transcribed by \
a speech recognizer, so a word may be wrong, and your reply to them is read aloud. Reply with only a line starting `SPOKEN:` \
with one to three short plain sentences, no code, paths, tables or links. Add nothing after it unless the user asks for \
details or the answer cannot be spoken (code, a list, a link); then put a line `---` and that part.]";
/// The start of [`VOICE_NOTE`], by which a context is known to hold it.
const NOTE_START: &str = "[Voice mode.";
/// What marks every spoken message.
const VOICE_TAG: &str = "[voice]";

/// The prompt of an utterance: tagged, with the note in front when `context` does not hold it yet.
fn voice_prompt(context: &[Message], text: &str) -> String {
    let noted = context
        .iter()
        .any(|m| matches!(m, Message::User(user) if user.content.text().starts_with(NOTE_START)));
    if noted {
        format!("{VOICE_TAG} {text}")
    } else {
        format!("{VOICE_NOTE}\n\n{VOICE_TAG} {text}")
    }
}

/// The shortest utterance with voice that is a sentence (operator, 2026-12-21): less is noise, and a final of it is dropped.
const MIN_VOICED_MS: u64 = 400;

/// Stock phrases a speech recogniser writes for silence or noise (whole transcripts, after the normalisation of
/// `drop_reason`).
const STOCK: [&str; 8] = [
    "thank you",
    "thanks",
    "thanks for watching",
    "you",
    "bye",
    "not a thing",
    "blank audio",
    "subtitles by the amara org",
];

/// Why a final transcript is not a prompt: too little voiced audio, no words, or a stock phrase. The reason goes to the
/// log; the text does not. `None` when the transcript is kept.
fn drop_reason(text: &str, voiced_ms: u64) -> Option<String> {
    if voiced_ms < MIN_VOICED_MS {
        return Some(format!("{voiced_ms} ms voiced (under {MIN_VOICED_MS} ms)"));
    }
    let spoken = without_tags(text);
    if !spoken.chars().any(char::is_alphabetic) {
        return Some("only a sound tag or no words".to_owned());
    }
    let words: String = spoken
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    if words.is_empty() {
        return Some("no words (empty or punctuation only)".to_owned());
    }
    if STOCK.contains(&words.as_str()) {
        return Some("stock phrase of a recogniser".to_owned());
    }
    None
}

/// The text without bracketed or parenthesised tags (`"[Music]"`, `"(upbeat music)"`): a recogniser writes them for sounds, not
/// words. Unclosed tags run to the end.
fn without_tags(text: &str) -> String {
    let mut out = String::new();
    let mut close: Option<char> = None;
    for c in text.chars() {
        match close {
            Some(end) if c == end => close = None,
            Some(_) => {}
            None => match c {
                '[' => close = Some(']'),
                '(' => close = Some(')'),
                _ => out.push(c),
            },
        }
    }
    out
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

/// The answer being spoken: the SPOKEN parser, the cut of the answer's length, whether a stop ended it, and whether its
/// text came as deltas (a provider that sends the whole text at the end is read from the message).
struct Answer {
    parser: SpokenParser,
    cutter: Cutter,
    /// Whether a sentence of the answer has been spoken: the first one may be split into clause chunks.
    started: bool,
    stopped: bool,
    streamed: bool,
}

/// One running helper: its process and its stdin. Its stdout is read by a thread that holds the session id.
struct Helper {
    child: Child,
    stdin: ChildStdin,
}

/// One voice session of the helper: the helper, the answer in progress, and what is still playing (generation, words).
struct Live {
    id: u64,
    helper: Helper,
    link: Link,
    voice: String,
    speed: f64,
    next_generation: u64,
    answer: Option<Answer>,
    /// Sentences sent and not yet played: generation, word count, when it was sent (the `tts` timing).
    pending: Vec<(u64, usize, Instant)>,
    /// When the last utterance ended (the `stt` timing), and its voiced length (the noise rule).
    speech_end: Option<Instant>,
    last_voiced_ms: u64,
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
        let spawned = Process::new(&path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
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
        let previous = self.lock().replace(Live {
            id,
            helper,
            link,
            voice: config.voice.clone(),
            speed: config.speed.get(),
            next_generation: 1,
            answer: None,
            pending: Vec::new(),
            speech_end: None,
            last_voiced_ms: 0,
        });
        if let Some(previous) = previous {
            previous.close();
        }
        let voice = Arc::clone(self);
        std::thread::spawn(move || read_events(stdout, id, &voice));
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
            VoiceCommand::Speed(speed) => live.speed = f64::from(speed.hundredths()) / 100.0,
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
            } => {
                self.speech_end = Some(Instant::now());
                self.last_voiced_ms = *voiced_ms;
                log(&format!("speech end: {voiced_ms} ms voiced, {audio_ms} ms audio"));
            }
            Event::Error { kind, detail } => log(&format!("helper error: {kind}: {detail}")),
            Event::Notice { kind, detail } if kind == "stt_fallback" => log(&format!("stt fallback: {detail}")),
            Event::Notice { kind, detail } => log(&format!("helper notice: {kind}: {detail}")),
            Event::Device { event, name } => log(&format!("device {event}: {name}")),
            Event::BargeConfirm { onset_ms, .. } => log(&format!("barge-in confirmed (onset {onset_ms} ms)")),
            _ => {}
        }
        match event {
            Event::Ready { .. } | Event::ProbeResult { .. } | Event::SpeechStart { .. } | Event::SpeechEnd { .. } => {}
            Event::BargeConfirm { .. } => {
                self.stop_speech();
                self.link.show(SpeechEvent::Interrupted);
            }
            Event::Speaking {
                generation,
                audio_ms,
                word_ends_ms,
                ..
            } => {
                if let (Some(ms), Some((_, words, _))) =
                    (audio_ms, self.pending.iter().find(|(g, _, _)| *g == generation))
                {
                    self.link.show(SpeechEvent::SentenceStart {
                        words: *words,
                        ms,
                        ends: word_ends_ms,
                    });
                }
                if let Some((_, _, sent)) = self.pending.iter().find(|(g, _, _)| *g == generation) {
                    log(&format!(
                        "tts first audio {} ms after the sentence was sent",
                        sent.elapsed().as_millis()
                    ));
                }
                self.link.show(SpeechEvent::Speaking);
            }
            Event::Played { generation, reason, .. } => self.played(generation, &reason),
            Event::Device { event, .. } => {
                if event == "lost" {
                    self.link.notice(DEVICE_LOST);
                }
            }
            Event::Transcript { kind, text } => {
                if kind == "partial" {
                    self.link.show(SpeechEvent::Partial(text));
                } else if let Some(reason) = drop_reason(&text, self.last_voiced_ms) {
                    log(&format!("dropped final: {reason}"));
                } else {
                    if let Some(end) = self.speech_end {
                        log(&format!(
                            "stt answer {} ms after the end of speech ({} chars)",
                            end.elapsed().as_millis(),
                            text.chars().count()
                        ));
                    }
                    self.heard(text);
                }
            }
            Event::Notice { kind, detail } => match kind.as_str() {
                "push_to_talk" | "not_spoken" => self.link.notice(&detail),
                "half_duplex" => self.link.show(SpeechEvent::Note(detail)),
                _ => {}
            },
            Event::Error { kind, .. } => return self.error(&kind),
        }
        false
    }

    /// An utterance's final text: "Heard" on the strip, then the prompt (a steer while the agent runs).
    #[expect(
        clippy::needless_pass_by_value,
        reason = "the text is cloned for the strip and moved into the prompt"
    )]
    fn heard(&mut self, text: String) {
        self.link.show(SpeechEvent::Heard(text.clone()));
        let prompt = voice_prompt(&self.link.agent.messages(), &text);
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
        self.link.show(SpeechEvent::Thinking);
    }

    /// A sentence's playback ended: its words are spoken; when nothing plays any more the answer is done.
    fn played(&mut self, generation: u64, reason: &str) {
        let Some(at) = self.pending.iter().position(|(g, _, _)| *g == generation) else {
            return;
        };
        let (_, words, sent) = self.pending.remove(at);
        log(&format!(
            "played sentence {generation}: {reason}, {} ms after it was sent",
            sent.elapsed().as_millis()
        ));
        if reason == "done" {
            for _ in 0..words {
                self.link.show(SpeechEvent::WordSpoken);
            }
        }
        if self.pending.is_empty() {
            self.link.show(SpeechEvent::SpeechDone);
        }
    }

    /// A helper fault: its kind names the failure (the detail is the helper's and is not shown). True when voice turns off.
    fn error(&mut self, kind: &str) -> bool {
        match kind {
            "stt_down" => self.link.notice(TRANSCRIPTION_DOWN),
            "tts_down" => self.link.notice(SPEECH_DOWN),
            "no_output" => self.link.notice(NO_SPEAKER),
            "source_stalled" => self.link.notice(MIC_STOPPED),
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

    /// An agent event of this session: a new assistant message starts an answer; its text deltas are parsed; its end
    /// flushes the parser.
    #[expect(
        clippy::excessive_nesting,
        reason = "a voice worker: the shape follows the protocol steps and the event loop"
    )]
    fn agent_event(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::MessageStart { message } if matches!(**message, Message::Assistant(_)) => {
                self.answer = Some(Answer {
                    parser: SpokenParser::new(),
                    cutter: Cutter::new(),
                    started: false,
                    stopped: false,
                    streamed: false,
                });
                self.link.show(SpeechEvent::NewAnswer);
            }
            AgentEvent::MessageUpdate {
                assistant_message_event: AssistantEvent::TextDelta { delta, .. },
            } => {
                if let Some(answer) = self.answer.as_mut() {
                    answer.streamed = true;
                    let spoken = answer.parser.push(delta);
                    self.speak(spoken);
                }
            }
            AgentEvent::MessageEnd { message } if matches!(**message, Message::Assistant(_)) => {
                let whole = match &**message {
                    Message::Assistant(assistant) => text_of(&assistant.content),
                    _ => String::new(),
                };
                log(&format!("answer ended ({} chars)", whole.chars().count()));
                if let Some(answer) = self.answer.as_mut() {
                    let mut spoken = Vec::new();
                    if !answer.streamed {
                        spoken.extend(answer.parser.push(&whole));
                    }
                    spoken.extend(answer.parser.finish());
                    self.speak(spoken);
                }
            }
            _ => {}
        }
    }

    /// Sends the spoken sentences of the answer: each through the speech text pass and the length cut, then to the helper.
    #[expect(
        clippy::excessive_nesting,
        reason = "a voice worker: the shape follows the protocol steps and the event loop"
    )]
    fn speak(&mut self, sentences_of: Vec<String>) {
        let Some(answer) = self.answer.as_mut() else { return };
        if answer.stopped {
            return;
        }
        for sentence in sentences_of {
            for part in sentences(&pass(&sentence)) {
                let Some(text) = answer.cutter.fit(&part) else { return };
                // The answer's first sentence may end at a clause mark (faster first audio); the cut counted it once.
                let chunks = if answer.started {
                    vec![text]
                } else {
                    first_chunks(&text)
                };
                answer.started = true;
                for chunk in chunks {
                    let generation = self.next_generation;
                    self.next_generation += 1;
                    self.pending
                        .push((generation, chunk.split_whitespace().count(), Instant::now()));
                    log(&format!(
                        "tts request: sentence {generation}, {} chars",
                        chunk.chars().count()
                    ));
                    self.helper.send(&Command::Speak {
                        generation,
                        text: chunk.clone(),
                        voice: self.voice.clone(),
                        speed: self.speed,
                    });
                    self.link.show(SpeechEvent::Produced(chunk));
                }
            }
        }
    }

    /// Stops the speech: every sentence still queued is dropped, and the rest of this answer is not spoken.
    fn stop_speech(&mut self) {
        for (generation, _, _) in self.pending.drain(..) {
            self.helper.send(&Command::Stop { generation });
        }
        if let Some(answer) = self.answer.as_mut() {
            answer.stopped = true;
        }
    }

    /// Closes the helper: it releases its devices and exits; a helper that does not exit in time is killed.
    fn close(self) {
        let Live { mut helper, .. } = self;
        helper.send(&Command::Close);
        drop(helper.stdin);
        reap(helper.child, true);
    }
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

#[cfg(test)]
mod tests {
    use spidair_types::{Message, UserContent, UserMessage};

    use super::{VOICE_NOTE, drop_reason, voice_prompt};

    fn user(text: &str) -> Message {
        Message::User(UserMessage {
            content: UserContent::Text(text.to_owned()),
            timestamp: 0,
            extra: serde_json::Map::default(),
        })
    }

    #[test]
    fn the_voice_note_is_sent_once_and_again_when_the_context_lost_it() {
        let first = voice_prompt(&[], "hello");
        assert!(first.starts_with(VOICE_NOTE) && first.ends_with("[voice] hello"));
        let context = [user("typed"), user(&first)];
        assert_eq!(voice_prompt(&context, "again"), "[voice] again");
        // After a compaction the messages that held it are gone.
        assert!(voice_prompt(&[user("summary of the session")], "and now").starts_with(VOICE_NOTE));
    }

    /// The noise the operator heard: a 160 ms fragment became "Not a thing." (2026-12-21).
    #[test]
    fn a_fragment_under_400_ms_is_dropped_whatever_its_words() {
        assert!(drop_reason("Not a thing.", 160).is_some());
        assert!(drop_reason("Check the failing pods.", 399).is_some());
        assert_eq!(drop_reason("Check the failing pods.", 400), None);
    }

    /// The noise the operator heard: whisper writes a tag for music or silence (2026-12-21).
    #[test]
    fn a_sound_tag_alone_is_dropped_and_words_beside_one_are_kept() {
        assert!(drop_reason("(upbeat music)", 1000).is_some());
        assert!(drop_reason("[Music]", 1000).is_some());
        assert!(drop_reason("[BLANK_AUDIO]", 1000).is_some());
        assert!(drop_reason("(silence)", 1000).is_some());
        assert_eq!(drop_reason("Check the pods [music]", 1000), None);
    }

    #[test]
    fn empty_punctuation_and_stock_transcripts_are_dropped() {
        assert!(drop_reason("", 1000).is_some(), "empty");
        assert!(drop_reason(" ... ", 1000).is_some(), "punctuation only");
        assert!(drop_reason("Thank you.", 1000).is_some(), "stock phrase");
        assert!(drop_reason("you", 1000).is_some(), "a single 'you'");
        assert!(
            drop_reason("Thank you, I need the pods.", 1000).is_none(),
            "words beyond a stock phrase are kept"
        );
    }
}
