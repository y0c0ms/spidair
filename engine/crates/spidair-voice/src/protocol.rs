//! The helper's wire format (design 4.2): one JSON object per line. Commands come from the TUI on stdin, events go to the
//! TUI on stdout. The tag key is `cmd` for commands and `ev` for events (the design does not name it).
//! P2: the types, the encode and decode functions. `rig_suspend` is a rig-only command (a device lost mid-playback).
//! P3 adds the `transcript` and `notice` events (the change record lists them).

use serde::{Deserialize, Serialize};
use serde_json::error::Category;

/// The `open` command. The rig-only fields are read only when the helper runs with `--rig`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Open {
    /// Capture device, or null for the default.
    pub device_in: Option<String>,
    /// Playback device, or null for the default.
    pub device_out: Option<String>,
    /// `open_mic`, `push_to_talk`, or `dictation`: one recording of hold to speak from now on, with no conversation
    /// beside it. It opens no output, no echo canceller and no voice detector.
    pub mode: String,
    /// Silence that ends an utterance (default 1000).
    pub silence_ms: u32,
    /// Rig only: the WAV file read as the capture input (VM-170).
    pub mic_file: Option<String>,
    /// Rig only: the name of the null sink that playback goes to (VM-171).
    pub sink: Option<String>,
    /// Rig only: how the reference reaches the canceller. `aux` is linked (the spike's AUX0/AUX1 on a pro-audio
    /// device); `stereo` is the unlinked case of the spike (FL/FR, no link, silent reference; F1, VM-173).
    pub reference_map: Option<String>,
    /// Rig only: start the reference sink SUSPENDED, as the spike's sink went (F2).
    pub rig_suspend_sink: Option<bool>,
    /// Rig only: the folder where `play` finds `<pcm_ref>.pcm` (raw s16 little-endian, 24 kHz).
    pub rig_pcm_dir: Option<String>,
    /// The speech-to-text endpoint (`voice.sttUrl`, design 13). Checked by a connection at open: a refused connection is
    /// an `error` of kind `stt_down` (F13). Requests go to it, with `stt_model` when one is named.
    pub stt_url: Option<String>,
    /// The model name sent with each transcription to `stt_url` (`voice.sttModel`). Absent means the server's default.
    pub stt_model: Option<String>,
    /// The speech-to-text endpoint tried once when `stt_url` cannot answer (`voice.sttFallbackUrl`). Its requests carry no
    /// model. Absent means no fallback.
    pub stt_fallback_url: Option<String>,
    /// The text-to-speech endpoint (`voice.ttsUrl`). Checked by a connection at open: a refused connection is an `error`
    /// of kind `tts_down` (F12). Nothing is sent to it.
    pub tts_url: Option<String>,
    /// Barge-in (`voice.bargeIn`, VM-51): when false, the voice of a reply never confirms a barge-in. Absent means on.
    pub barge_in: Option<bool>,
    /// Barge-in without a canceller (`voice.bargeInWithoutCanceller`): when true, an output that does not say what it is,
    /// and for which no echo canceller can be loaded, counts as headphones: the mic stays open while a reply plays. It
    /// never does on an output that says it is a speaker. Absent means off.
    pub barge_in_without_canceller: Option<bool>,
    /// Whether what other programs play is kept from the agent (`voice.ignoreOtherAudio`): the echo canceller takes out
    /// all that the speakers play, not only the reply. Absent means on.
    #[serde(default)]
    pub ignore_other_audio: Option<bool>,
    /// The folder that keeps the audio of the phrases of `prepare`, so they are ready when voice turns on and the speech
    /// service is slow. Only those fixed phrases are written, never a reply. Absent means they are kept in memory only.
    #[serde(default)]
    pub phrase_dir: Option<String>,
}

/// A command from the TUI to the helper.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    /// Start capture and playback.
    Open(Open),
    /// Play the reference probe through the canceller and report ERLE.
    Probe {
        /// Length of the probe tone in milliseconds (1500 in the design).
        tone_ms: u32,
    },
    /// Play one sentence of generation `gen` (the wire field is `gen`). `u64::MAX` is not a generation: it is refused
    /// with an error of kind `reserved_generation`.
    Play {
        /// The generation id (`gen` on the wire).
        #[serde(rename = "gen")]
        generation: u64,
        /// The stream id of the PCM (s16, 24 kHz).
        pcm_ref: String,
    },
    /// Stop generation `gen` and drop its queue. `u64::MAX` is not a generation: it is refused with an error of kind
    /// `reserved_generation`, and nothing is dropped.
    Stop {
        /// The generation id (`gen` on the wire).
        #[serde(rename = "gen")]
        generation: u64,
    },
    /// Synthesise `text` with the TTS endpoint (`voice`, `speed`) and play it as one sentence of generation `gen`. The
    /// PCM never leaves the helper; a failed or out-of-bounds synthesis is an `error` or a `notice`, not played.
    Speak {
        /// The generation id (`gen` on the wire).
        #[serde(rename = "gen")]
        generation: u64,
        /// The sentence to speak (plain words, after the speech text pass).
        text: String,
        /// The voice name (`voice.voice`).
        voice: String,
        /// The speed it is played at (`voice.speed`), 0.75 to 2.0. It is synthesised at 1 and stretched at playback.
        speed: f64,
        /// It goes ahead of the sentences that still wait for their audio, when its own is ready (an acknowledgement).
        #[serde(default)]
        ahead: bool,
    },
    /// The speed of the playback from now on, of what plays now too. Nothing is synthesised again.
    Tempo {
        /// 0.75 to 2.0.
        speed: f64,
    },
    /// Stop the playback where it is (`on`), or go on from there: the user spoke over the reply, and it is not known yet
    /// whether it was meant.
    Hold {
        /// Whether the playback waits.
        on: bool,
    },
    /// The settings changed while voice is on: take over the devices, the services, the silence and the barge-in of this
    /// `open`. What is queued and playing goes on.
    Configure(Open),
    /// Render these phrases ahead of time (no playback): a later `speak` of one of them plays at once.
    Prepare {
        /// The phrases.
        texts: Vec<String>,
        /// The voice name (`voice.voice`).
        voice: String,
        /// The speaking speed (`voice.speed`).
        speed: f64,
    },
    /// The echo canceller let the reply through (the host heard its own words back): stop trusting it, so the mic closes
    /// while a reply plays, until the output changes.
    DistrustCanceller,
    /// Half-duplex gate on or off.
    Gate {
        /// Whether the gate is on.
        on: bool,
    },
    /// Hold to speak: down starts a recording on the open mic, up ends it. It is written down once and comes back in
    /// `dictation` events; the conversation hears nothing of it.
    Dictate {
        /// Whether the key or the button is held.
        down: bool,
    },
    /// Throw the recording of hold to speak away (Esc).
    Discard,
    /// Push-to-talk key state.
    Ptt {
        /// Whether the key is down.
        down: bool,
    },
    /// Mic muted (no frames forwarded).
    Mute {
        /// Whether the mic is muted.
        on: bool,
    },
    /// Rig only: the reference sink is lost now (SUSPENDED). Playing sentences stop with `device_lost` (the race tests).
    RigSuspend,
    /// Unload the canceller, release the devices and exit.
    Close,
}

/// An event from the helper to the TUI. Only `transcript` carries text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "ev", rename_all = "snake_case")]
pub enum Event {
    /// After `open`, and again after each probe (only a probe changes the canceller state): the canceller state and the
    /// reference state.
    Ready {
        /// `ok` (the last probe reached 20 dB), `missing` (no probe has run) or `failed` (the last probe did not).
        aec: String,
        /// The reference sink state (`running` when healthy).
        reference_state: String,
    },
    /// The ERLE check.
    ProbeResult {
        /// The echo return loss enhancement in dB (pass at 20 or more).
        erle_db: f64,
        /// The reference sink state at the probe.
        reference_state: String,
    },
    /// Voiced audio, at least 150 ms sustained.
    SpeechStart {
        /// Time of the start, in milliseconds from `open`.
        t_ms: u64,
        /// The utterance's id, given once per utterance (see [`Event::Transcript`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        utt: Option<u64>,
    },
    /// End of an utterance; `t_ms` is the decision time.
    SpeechEnd {
        /// Decision time in milliseconds from `open`.
        t_ms: u64,
        /// Milliseconds of voiced audio in the utterance.
        voiced_ms: u64,
        /// Milliseconds of the utterance with its trailing silence removed.
        audio_ms: u64,
        /// The utterance's id, as its start had it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        utt: Option<u64>,
    },
    /// 250 ms of voiced audio that does not match the agent's recent speech.
    BargeConfirm {
        /// Decision time in milliseconds from `open`.
        t_ms: u64,
        /// Onset of the voiced audio in milliseconds from `open`.
        onset_ms: u64,
        /// How the echo was handled (`aec` for the canceller path).
        echo_mode: String,
    },
    /// Playback of a generation starts (its first sample reaches the output).
    Speaking {
        /// The generation id (`gen` on the wire).
        #[serde(rename = "gen")]
        generation: u64,
        /// Time of the start in milliseconds from `open`.
        t_ms: u64,
        /// How long the generation's audio is, in milliseconds (the host paces the word highlight by it).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        audio_ms: Option<u64>,
        /// The end of each word of the sentence in milliseconds from its first sample, when the speech service says (the
        /// word highlight follows them; without them the host paces by word length).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        word_ends_ms: Option<Vec<u64>>,
    },
    /// Playback of a generation finished or stopped (the wire field is `gen`).
    Played {
        /// The generation id (`gen` on the wire).
        #[serde(rename = "gen")]
        generation: u64,
        /// Time of the end in milliseconds from `open`.
        t_ms: u64,
        /// `done`, `stopped`, `device_lost`, `failed` (it could not be synthesised), `not_ready` (an `ahead`
        /// phrase that was not rendered yet) or `no_output` (no speaker works).
        reason: String,
    },
    /// A device changed: `lost`, `fallback` or `restored`.
    Device {
        /// The change: `lost`, `fallback` or `restored`.
        event: String,
        /// The device name.
        name: String,
    },
    /// A fault of the helper itself (no transcript text).
    Error {
        /// The fault class.
        kind: String,
        /// A short detail (no transcript text).
        detail: String,
    },
    /// A recognised text (P3, VM-15, VM-23). `kind` is `partial` (while the user speaks; the live line) or `final` (after the
    /// end of the utterance; shown as "Heard" and sent as the prompt). The one event that carries transcript text.
    Transcript {
        /// `partial` or `final`.
        kind: String,
        /// The recognised text, trimmed.
        text: String,
        /// Milliseconds of voiced audio in the utterance of a `final`. The latest `speech_end` may be of a later one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        voiced_ms: Option<u64>,
        /// Of a `final` that began over a reply: the milliseconds of voice while nothing of the reply sounded. The reply
        /// waits once it is spoken over: the user goes on, an echo does not.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alone_ms: Option<u64>,
        /// Of such a `final`: it was much quieter than the user is when no reply plays, as the rest of an echo is.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        faint: bool,
        /// Of a `final`: the utterance it is the words of, as its `speech_start` and `speech_end` had it. A final without
        /// it, or whose start the host does not know, is never an answer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        utt: Option<u64>,
    },
    /// What a recording of hold to speak says: a `level`, a `transcript`, a `notice` or an `error`.
    Dictation {
        /// The event.
        event: Box<Event>,
    },
    /// How loud the mic is while hold to speak records, about ten times a second. The first one says that the mic is open.
    Level {
        /// The meter's height, 0 to 100, over the range in which people speak.
        level: u8,
        /// Milliseconds recorded so far.
        ms: u64,
    },
    /// A notice that is not a fault (P3, VM-21): `vocab_prompt_inert` when the vocabulary prompt changed no word (the
    /// detail names the server setting), `not_words` when an utterance has no final, `other_audio` when it had none
    /// because another program's audio was taken out, `phrase_ready` when a phrase of `prepare` (the detail) plays
    /// without a wait. No transcript text. `utt` names the utterance of `not_words` and `other_audio`.
    Notice {
        /// The notice class.
        kind: String,
        /// A short detail (no transcript text).
        detail: String,
        /// The utterance of `not_words` and `other_audio`, as its start had it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        utt: Option<u64>,
    },
}

/// Encodes one command as a JSON line, with its trailing newline.
#[must_use]
pub fn command_line(command: &Command) -> String {
    line_of(command)
}

/// Encodes one event as a JSON line, with its trailing newline.
#[must_use]
pub fn event_line(event: &Event) -> String {
    line_of(event)
}

fn line_of<T: Serialize>(value: &T) -> String {
    let mut line = serde_json::to_string(value).unwrap_or_else(|_| String::from("{}"));
    line.push('\n');
    line
}

/// Decodes one command line (without its newline).
///
/// # Errors
/// When the line is not a known command. The error names the problem, never the content.
pub fn decode_command(line: &str) -> Result<Command, String> {
    serde_json::from_str(line.trim_end()).map_err(|e| decode_error(&e))
}

/// Decodes one event line (without its newline).
///
/// # Errors
/// When the line is not a known event.
pub fn decode_event(line: &str) -> Result<Event, String> {
    serde_json::from_str(line.trim_end()).map_err(|e| decode_error(&e))
}

/// The detail of a line that does not decode: its category, its position and the name of a missing field. Never the
/// value: serde's own message quotes the value that failed, which can be the user's audio text or prompt.
fn decode_error(e: &serde_json::Error) -> String {
    let category = match e.classify() {
        Category::Io => "io",
        Category::Syntax => "syntax",
        Category::Data => "data",
        Category::Eof => "end of line",
    };
    // serde gives no position for an error inside an internally tagged enum (its line is 0).
    let position = if e.line() > 0 {
        format!(" at line {} column {}", e.line(), e.column())
    } else {
        String::new()
    };
    let field = missing_field(&e.to_string()).map_or(String::new(), |field| format!(": missing field `{field}`"));
    format!("protocol: {category}{position}{field}")
}

/// The field a serde message reports as missing (`missing field `name` at line ...`). Its name is the schema's, not the user's.
fn missing_field(message: &str) -> Option<&str> {
    message.strip_prefix("missing field `")?.split('`').next()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// The JSON object of an encoded line; Null when the line does not parse (the assertion then names the field).
    fn parse(line: &str) -> Value {
        serde_json::from_str(line.trim_end()).unwrap_or(Value::Null)
    }

    fn open_with_rig_fields() -> Open {
        Open {
            device_in: None,
            device_out: None,
            mode: "open_mic".into(),
            silence_ms: 1000,
            mic_file: Some("/tmp/clip.wav".into()),
            sink: Some("voice_rig_sink".into()),
            reference_map: None,
            rig_suspend_sink: None,
            rig_pcm_dir: None,
            stt_url: None,
            stt_model: None,
            stt_fallback_url: None,
            tts_url: None,
            barge_in: None,
            barge_in_without_canceller: None,
            ignore_other_audio: None,
            phrase_dir: None,
        }
    }

    #[test]
    fn protocol_open_encodes_design_fields() {
        let v = parse(&command_line(&Command::Open(open_with_rig_fields())));
        assert_eq!(v["cmd"], json!("open"), "open must carry cmd=open");
        assert_eq!(v["device_in"], Value::Null, "device_in is null for the default");
        assert_eq!(v["device_out"], Value::Null, "device_out is null for the default");
        assert_eq!(v["mode"], json!("open_mic"));
        assert_eq!(v["silence_ms"], json!(1000));
        assert_eq!(v["mic_file"], json!("/tmp/clip.wav"));
        assert_eq!(v["sink"], json!("voice_rig_sink"));
    }

    #[test]
    fn protocol_probe_play_stop_encode_design_fields() {
        let probe = parse(&command_line(&Command::Probe { tone_ms: 1500 }));
        assert_eq!(probe["cmd"], json!("probe"));
        assert_eq!(probe["tone_ms"], json!(1500));
        let play = parse(&command_line(&Command::Play {
            generation: 3,
            pcm_ref: "s3".into(),
        }));
        assert_eq!(play["cmd"], json!("play"));
        assert_eq!(play["gen"], json!(3));
        assert_eq!(play["pcm_ref"], json!("s3"));
        let stop = parse(&command_line(&Command::Stop { generation: 3 }));
        assert_eq!(stop["cmd"], json!("stop"));
        assert_eq!(stop["gen"], json!(3));
    }

    #[test]
    fn protocol_gate_ptt_mute_close_encode_design_fields() {
        let gate = parse(&command_line(&Command::Gate { on: true }));
        assert_eq!(gate["cmd"], json!("gate"));
        assert_eq!(gate["on"], json!(true));
        let ptt = parse(&command_line(&Command::Ptt { down: true }));
        assert_eq!(ptt["cmd"], json!("ptt"));
        assert_eq!(ptt["down"], json!(true));
        let mute = parse(&command_line(&Command::Mute { on: false }));
        assert_eq!(mute["cmd"], json!("mute"));
        assert_eq!(mute["on"], json!(false));
        let close = parse(&command_line(&Command::Close));
        assert_eq!(close["cmd"], json!("close"));
    }

    #[test]
    fn protocol_lines_are_one_json_object_per_line() {
        let commands = [
            Command::Open(open_with_rig_fields()),
            Command::Probe { tone_ms: 1500 },
            Command::Play {
                generation: 1,
                pcm_ref: "s1".into(),
            },
            Command::Stop { generation: 1 },
            Command::Gate { on: true },
            Command::Ptt { down: false },
            Command::Mute { on: true },
            Command::Close,
        ];
        for command in &commands {
            let line = command_line(command);
            assert!(line.ends_with('\n'), "a JSON line ends with a newline: {line:?}");
            assert_eq!(line.matches('\n').count(), 1, "exactly one newline per line: {line:?}");
            assert!(parse(&line).is_object(), "each line is one JSON object: {line:?}");
        }
    }

    #[test]
    fn protocol_ready_and_probe_result_decode() {
        let ready = decode_event(r#"{"ev":"ready","aec":"ok","reference_state":"running"}"#);
        assert_eq!(
            ready,
            Ok(Event::Ready {
                aec: "ok".into(),
                reference_state: "running".into()
            })
        );
        let probe = decode_event(r#"{"ev":"probe_result","erle_db":27.5,"reference_state":"running"}"#);
        assert_eq!(
            probe,
            Ok(Event::ProbeResult {
                erle_db: 27.5,
                reference_state: "running".into()
            })
        );
    }

    #[test]
    fn protocol_speech_and_barge_events_decode() {
        let start = decode_event(r#"{"ev":"speech_start","t_ms":412}"#);
        assert_eq!(start, Ok(Event::SpeechStart { t_ms: 412, utt: None }));
        let end = decode_event(r#"{"ev":"speech_end","t_ms":2700,"voiced_ms":1200,"audio_ms":1250}"#);
        assert_eq!(
            end,
            Ok(Event::SpeechEnd {
                t_ms: 2700,
                voiced_ms: 1200,
                audio_ms: 1250,
                utt: None
            })
        );
        let numbered = decode_event(r#"{"ev":"speech_start","t_ms":412,"utt":7}"#);
        assert_eq!(
            numbered,
            Ok(Event::SpeechStart {
                t_ms: 412,
                utt: Some(7)
            })
        );
        let notice = decode_event(r#"{"ev":"notice","kind":"not_words","detail":"d","utt":9}"#);
        assert_eq!(
            notice,
            Ok(Event::Notice {
                kind: "not_words".into(),
                detail: "d".into(),
                utt: Some(9)
            })
        );
        let wire = event_line(&Event::SpeechStart { t_ms: 1, utt: Some(3) });
        assert_eq!(parse(&wire)["utt"], json!(3), "the id goes on the wire");
        assert!(
            !event_line(&Event::SpeechStart { t_ms: 1, utt: None }).contains("utt"),
            "no id, no field"
        );
        let barge = decode_event(r#"{"ev":"barge_confirm","t_ms":900,"onset_ms":650,"echo_mode":"aec"}"#);
        assert_eq!(
            barge,
            Ok(Event::BargeConfirm {
                t_ms: 900,
                onset_ms: 650,
                echo_mode: "aec".into()
            })
        );
    }

    #[test]
    fn protocol_played_device_error_events_decode() {
        let played = decode_event(r#"{"ev":"played","gen":3,"t_ms":5000,"reason":"done"}"#);
        assert_eq!(
            played,
            Ok(Event::Played {
                generation: 3,
                t_ms: 5000,
                reason: "done".into()
            })
        );
        let device = decode_event(r#"{"ev":"device","event":"lost","name":"default"}"#);
        assert_eq!(
            device,
            Ok(Event::Device {
                event: "lost".into(),
                name: "default".into()
            })
        );
        let error = decode_event(r#"{"ev":"error","kind":"device","detail":"no sink"}"#);
        assert_eq!(
            error,
            Ok(Event::Error {
                kind: "device".into(),
                detail: "no sink".into()
            })
        );
    }

    #[test]
    fn protocol_decode_rejects_unknown_event() {
        assert_eq!(
            decode_event(r#"{"ev":"speech_start","t_ms":1}"#),
            Ok(Event::SpeechStart { t_ms: 1, utt: None }),
            "a known event decodes first"
        );
        assert!(
            decode_event(r#"{"ev":"laugh","t_ms":1}"#).is_err(),
            "an unknown event is refused"
        );
    }

    /// A line that does not decode is reported by category, position and the missing field's name. The value that failed
    /// (here the user's words) is never in the detail: it can be audio text or a prompt.
    #[test]
    fn a_decode_error_names_the_field_and_never_its_value() {
        let wrong_type = decode_event(r#"{"ev":"transcript","kind":7,"text":"my private words"}"#)
            .expect_err("kind must be a string");
        assert!(wrong_type.starts_with("protocol: data"), "{wrong_type}");
        assert!(!wrong_type.contains("my private words"), "{wrong_type}");

        let bad_value = decode_command(r#"{"cmd":"gate","on":"hello secret"}"#).expect_err("on must be a bool");
        assert!(!bad_value.contains("hello secret"), "{bad_value}");

        let missing = decode_command(r#"{"cmd":"gate"}"#).expect_err("on is required");
        assert_eq!(missing, "protocol: data: missing field `on`");

        let syntax = decode_command("{\"cmd\": oops").expect_err("not JSON");
        assert!(syntax.starts_with("protocol: syntax at line 1 column"), "{syntax}");
    }
}
