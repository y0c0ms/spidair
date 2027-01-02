//! Rig mode (P2; VM-170, VM-171, VM-173, F1, F2): recorded input, null sinks and the simulated echo path. No device is
//! opened. The main loop reads commands (a thread reads stdin) and mic frames (a thread paces the WAV at real time), and
//! answers with events on stdout, one JSON object per line (design 4.2).

pub(crate) mod mic;
mod recover;
pub(crate) mod session;

use crate::clients::{ClientError, Endpoint, reachable, stt_event, tts_event};
use crate::dictate::{self, Dictation};
use crate::protocol::{Command, Event, Open, decode_command, event_line};
use session::Session;
use std::io::{BufRead, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// The exit code when stdin cannot be read as UTF-8 text (or cannot be read): the helper stops with an error (finding 4).
const EXIT_STDIN: i32 = 1;
/// How long the main loop waits for a message before it checks the mic watchdog.
const POLL: Duration = Duration::from_millis(100);
/// No frame for this long while a clip is open: the source is stalled (an error, never silence). One second is 31 frames
/// missed; the open utterance is closed at the stall, so a stall of a longer source ends its speech before the source ends.
const STALL: Duration = Duration::from_secs(1);

/// What the reader threads send to the main loop.
#[derive(Debug)]
pub(crate) enum Msg {
    /// A command from stdin.
    Cmd(Command),
    /// A stdin line that is not a command (the detail names the problem).
    BadLine(String),
    /// stdin ended: the helper closes.
    StdinEnd,
    /// A stdin line is not UTF-8 text, or stdin cannot be read: the helper stops with an error.
    StdinError,
    /// One capture frame of 512 samples (from the mic clip, or silence once the clip ended).
    Frame(Vec<i16>),
    /// 512 samples of what the speakers play.
    Room(Vec<i16>),
    /// 512 samples of the mic before the echo canceller.
    Plain(Vec<i16>),
    /// A speech-to-text request answered (from its own thread).
    Stt(crate::transcribe::Done),
    /// Whether the window of utterance `.0` that ended at sample `.1` is the user (none: it cannot be told).
    Speaker(u64, u64, Option<bool>),
    /// A speech-to-text request of a dictation answered (from its own thread).
    Dictated(u64, dictate::Answer),
    /// The mic clip cannot be read (the detail names why).
    MicFault(String),
    /// A synthesis request answered (from its own thread).
    Synth(Synth),
    /// A device, card or default changed (`pactl subscribe`).
    Devices,
    /// The device events ended without the session stopping them: the sound server went away.
    WatchEnded,
    /// The playback tool stopped after a failed write: the detail is its exit status.
    OutputFault(String),
}

/// The answer of one synthesis: what was asked, and the PCM or the failure.
#[derive(Debug)]
pub(crate) struct Synth {
    pub(crate) request: crate::speak_queue::Request,
    /// How long the synthesis service took (the request alone, not the queue).
    pub(crate) elapsed: Duration,
    pub(crate) result: Result<crate::clients::Timed, ClientError>,
}

#[cfg(test)]
thread_local! {
    /// The events this thread emitted, for the unit tests.
    static EMITTED: std::cell::RefCell<Vec<Event>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The events emitted on this thread since the last call.
#[cfg(test)]
pub(crate) fn emitted() -> Vec<Event> {
    EMITTED.take()
}

/// Writes one event to stdout as a JSON line.
pub(crate) fn emit(event: &Event) {
    #[cfg(test)]
    EMITTED.with_borrow_mut(|events| events.push(event.clone()));
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(event_line(event).as_bytes());
    let _ = out.flush();
}

/// Runs the helper until stdin ends or `close`, and returns the exit code. Commands come on stdin: the first `open` starts
/// the devices (the default ones when `device_in` and `device_out` are null), or the rig's recorded input when it names a
/// `mic_file`.
#[must_use]
pub fn run() -> i32 {
    let (tx, rx) = mpsc::channel();
    spawn_stdin(tx.clone());
    let mut helper = Helper {
        tx,
        session: None,
        dictation: None,
        dictations: 0,
        opened: None,
        muted: false,
        last_frame: Instant::now(),
        stalled: false,
        exit_code: 0,
    };
    helper.serve(&rx)
}

fn spawn_stdin(tx: Sender<Msg>) {
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else {
                let _ = tx.send(Msg::StdinError);
                return;
            };
            if line.trim().is_empty() {
                continue;
            }
            let msg = match decode_command(&line) {
                Ok(command) => Msg::Cmd(command),
                Err(detail) => Msg::BadLine(detail),
            };
            if tx.send(msg).is_err() {
                return;
            }
        }
        let _ = tx.send(Msg::StdinEnd);
    });
}

/// A command came before `open`.
fn not_open() {
    emit(&Event::Error {
        kind: "not_open".into(),
        detail: "the command needs an open helper".into(),
    });
}

/// The speech services named in `open` are checked by a connection (nothing is sent). A refused one is an `error` of kind
/// `stt_down` or `tts_down` (F12, F13), with no text in it.
fn check_services(open: &Open) {
    // A refused main speech endpoint is no error while its fallback accepts connections (voice.sttFallbackUrl).
    if let Some(url) = open.stt_url.as_deref()
        && let Err(error) = reachable_url(url)
        && open
            .stt_fallback_url
            .as_deref()
            .is_none_or(|fallback| reachable_url(fallback).is_err())
    {
        emit(&stt_event(&error));
    }
    if let Some(url) = open.tts_url.as_deref()
        && let Err(error) = reachable_url(url)
    {
        emit(&tts_event(&error));
    }
}

fn reachable_url(url: &str) -> Result<(), ClientError> {
    Endpoint::parse(url).and_then(|endpoint| reachable(&endpoint))
}

/// Whether the main loop goes on.
#[derive(Debug, PartialEq, Eq)]
enum Flow {
    Go,
    Stop,
}

struct Helper {
    tx: Sender<Msg>,
    session: Option<Session>,
    /// The recording of hold to speak: alone after an `open` with the mode `dictation`, else on the session's mic.
    dictation: Option<Dictation>,
    /// How many there were.
    dictations: u64,
    /// What the session was opened with, as it was last configured.
    opened: Option<Open>,
    /// The TUI muted the session. It is muted while a dictation records, too.
    muted: bool,
    last_frame: Instant,
    stalled: bool,
    /// The exit code the helper returns: 0, or `EXIT_STDIN` when stdin failed.
    exit_code: i32,
}

impl Helper {
    /// The main loop: runs until stdin ends, `close` or a stdin error; returns the exit code.
    fn serve(&mut self, rx: &Receiver<Msg>) -> i32 {
        loop {
            let flow = match rx.recv_timeout(POLL) {
                Ok(msg) => self.handle(msg),
                Err(RecvTimeoutError::Timeout) => Flow::Go,
                Err(RecvTimeoutError::Disconnected) => Flow::Stop,
            };
            if flow == Flow::Stop {
                break;
            }
            if let Some(session) = self.session.as_mut()
                && session.follow_devices(Instant::now())
            {
                // The devices were reopened: the frames that did not come meanwhile are no stall.
                self.last_frame = Instant::now();
                self.stalled = false;
            }
            self.check_stall();
            if let Some(dictation) = self.dictation.as_mut() {
                dictation.tick(Instant::now());
                self.keep_mute();
            }
        }
        if let Some(dictation) = self.dictation.take() {
            dictation.close();
        }
        if let Some(session) = self.session.take() {
            session.close();
        }
        self.exit_code
    }

    /// A frame recorded beside the mic: what the speakers play, or the mic before the echo canceller.
    fn heard(&mut self, frame: &[i16], played: bool) {
        if let Some(session) = self.session.as_mut() {
            if played {
                session.room_frame(frame);
            } else {
                session.plain_frame(frame);
            }
        }
    }

    fn handle(&mut self, msg: Msg) -> Flow {
        match msg {
            Msg::Cmd(command) => return self.command(command),
            Msg::Frame(frame) => {
                self.last_frame = Instant::now();
                self.stalled = false;
                if let Some(session) = self.session.as_mut() {
                    session.frame(&frame);
                }
                if let Some(dictation) = self.dictation.as_mut() {
                    dictation.frame(&frame, self.last_frame);
                }
            }
            Msg::Room(frame) => self.heard(&frame, true),
            Msg::Plain(frame) => self.heard(&frame, false),
            Msg::Stt(done) => {
                if let Some(session) = self.session.as_mut() {
                    session.stt_done(done);
                }
            }
            Msg::Speaker(utt, at, him) => {
                if let Some(session) = self.session.as_mut() {
                    session.speaker(utt, at, him);
                }
            }
            Msg::Dictated(id, answer) => {
                if let Some(dictation) = self.dictation.as_mut() {
                    dictation.answered(id, answer, Instant::now());
                }
            }
            Msg::OutputFault(detail) => {
                if let Some(event) = self
                    .session
                    .as_mut()
                    .and_then(|session| session.output_fault(detail, Instant::now()))
                {
                    emit(&event);
                }
            }
            Msg::Synth(synth) => {
                if let Some(session) = self.session.as_mut() {
                    session.synth_done(synth);
                }
            }
            Msg::Devices => {
                if let Some(session) = self.session.as_mut() {
                    session.devices_changed(Instant::now());
                }
            }
            Msg::WatchEnded => {
                if let Some(session) = self.session.as_mut() {
                    session.watch_ended(Instant::now());
                }
            }
            Msg::MicFault(detail) => {
                if let Some(dictation) = self.dictation.as_mut() {
                    dictation.mic_gone(Instant::now());
                }
                if let Some(event) = self
                    .session
                    .as_mut()
                    .and_then(|session| session.mic_fault(detail, Instant::now()))
                {
                    emit(&event);
                }
            }
            Msg::BadLine(detail) => emit(&Event::Error {
                kind: "protocol".into(),
                detail,
            }),
            Msg::StdinEnd => return Flow::Stop,
            Msg::StdinError => {
                emit(&Event::Error {
                    kind: "stdin_error".into(),
                    detail: "stdin is not UTF-8 text, or cannot be read".into(),
                });
                self.exit_code = EXIT_STDIN;
                return Flow::Stop;
            }
        }
        Flow::Go
    }

    fn command(&mut self, command: Command) -> Flow {
        match command {
            Command::Open(open) => self.open(&open),
            Command::Close => return Flow::Stop,
            Command::Dictate { down: true } => self.dictate(),
            Command::Dictate { down: false } => {
                if let Some(dictation) = self.dictation.as_mut() {
                    dictation.finish(Instant::now());
                }
            }
            Command::Discard => {
                if let Some(dictation) = self.dictation.take() {
                    dictation.close();
                }
                self.keep_mute();
            }
            Command::Mute { on } if self.session.is_some() => {
                self.muted = on;
                self.keep_mute();
            }
            Command::Configure(open) => match self.session.as_mut() {
                Some(session) => {
                    check_services(&open);
                    session.configure(&open, Instant::now());
                    self.opened = Some(open);
                    // Devices that were opened again send nothing for a moment: that is no stall.
                    self.last_frame = Instant::now();
                }
                None => not_open(),
            },
            other => match self.session.as_mut() {
                Some(session) => session.command(other),
                None => not_open(),
            },
        }
        Flow::Go
    }

    fn open(&mut self, open: &Open) {
        if self.session.is_some() || self.dictation.is_some() {
            emit(&Event::Error {
                kind: "already_open".into(),
                detail: "the helper is open; close it first".into(),
            });
            return;
        }
        self.last_frame = Instant::now();
        self.stalled = false;
        if open.mode == dictate::MODE {
            self.dictation = Dictation::open(open, self.tx.clone(), 0, Instant::now());
            return;
        }
        check_services(open);
        self.session = Some(Session::open(open, self.tx.clone()));
        self.opened = Some(open.clone());
        // The model load in `Session::open` can take seconds on a debug build: the stall clock starts after it, so frames
        // queued during the load are not a stall.
        self.last_frame = Instant::now();
    }

    /// Starts a recording of hold to speak on the session's mic.
    fn dictate(&mut self) {
        let Some(open) = self.opened.as_ref() else {
            not_open();
            return;
        };
        self.dictations += 1;
        self.dictation = Some(Dictation::on_open_mic(
            open,
            self.tx.clone(),
            self.dictations,
            Instant::now(),
        ));
        self.keep_mute();
    }

    /// The session hears nothing while a dictation records: what is said then is for the prompt.
    fn keep_mute(&mut self) {
        let on = self.muted || self.dictation.as_ref().is_some_and(Dictation::records);
        if let Some(session) = self.session.as_mut() {
            session.command(Command::Mute { on });
        }
    }

    /// The mic watchdog: a clip that delivers no frame for `STALL` is a stalled source, reported once until frames resume.
    /// The open utterance is closed at the stall (its `speech_end` comes now, not when the source ends).
    fn check_stall(&mut self) {
        if let Some(event) = self.stall_event(Instant::now()) {
            emit(&event);
        }
    }

    /// The `source_stalled` event, when the open clip has delivered no frame for longer than `STALL` at `now`. The clock is
    /// a parameter so a test can drive the watchdog without waiting.
    fn stall_event(&mut self, now: Instant) -> Option<Event> {
        let live = self.session.as_ref().is_some_and(Session::mic_live);
        if live && !self.stalled && now.saturating_duration_since(self.last_frame) > STALL {
            self.stalled = true;
            return self
                .session
                .as_mut()
                .and_then(|session| session.mic_lost("no capture frames for 1 s".into(), now));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{Helper, Msg, STALL};
    use crate::dsp::FRAME;
    use crate::protocol::{Command, Event};
    use crate::rig::session::Session;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    /// The frames of what plays and of the plain mic reach the session, told apart.
    #[test]
    fn room_and_plain_frames_reach_the_session_told_apart() {
        let (tx, _rx) = mpsc::channel();
        let mut helper = Helper {
            tx,
            session: Some(Session::for_test_live()),
            dictation: None,
            dictations: 0,
            opened: None,
            muted: false,
            last_frame: Instant::now(),
            stalled: false,
            exit_code: 0,
        };
        helper.session.as_mut().unwrap().start_for_test();
        let _ = helper.handle(Msg::Room(vec![7; FRAME]));
        let _ = helper.handle(Msg::Plain(vec![8; FRAME]));
        assert_eq!(
            helper.session.as_ref().unwrap().beside_for_test(),
            (vec![7; FRAME], vec![8; FRAME])
        );
    }

    /// The stall of a source that stops sending frames (P2 race, VM-170). The helper process's FIFO version is
    /// `tests/rig/race.rs` (unix only, mkfifo); this one drives the same watchdog through the main loop's channel, so it
    /// runs on every OS. The source sends one second of frames and then stops sending: no frame is invented.
    #[test]
    fn p2_race_source_stalled_emits_error_not_silence() {
        let (tx, rx) = mpsc::channel();
        let mut helper = Helper {
            tx: tx.clone(),
            session: Some(Session::for_test_live()),
            dictation: None,
            dictations: 0,
            opened: None,
            muted: false,
            last_frame: Instant::now(),
            stalled: false,
            exit_code: 0,
        };
        for _ in 0..31 {
            tx.send(Msg::Frame(vec![0; FRAME])).expect("the channel is open");
        }
        while let Ok(msg) = rx.try_recv() {
            let _ = helper.handle(msg);
        }
        let heard = helper.last_frame;
        let timeline = helper.session.as_ref().map(Session::timeline);
        assert_eq!(timeline, Some(31 * 512), "one second of frames reached the session");

        assert_eq!(
            helper.stall_event(heard + Duration::from_millis(900)),
            None,
            "inside the 1 s window the source is not stalled"
        );
        assert_eq!(
            helper.stall_event(heard + STALL + Duration::from_millis(100)),
            Some(Event::Error {
                kind: "source_stalled".into(),
                detail: "no capture frames for 1 s".into(),
            }),
            "a source that stops sending is reported as source_stalled, not as silence"
        );
        assert_eq!(
            helper.stall_event(heard + STALL + Duration::from_secs(5)),
            None,
            "the stall is reported once until frames resume"
        );
        assert_eq!(
            helper.session.as_ref().map(Session::timeline),
            timeline,
            "the stall invents no frame: the sink's timeline does not advance"
        );

        let _ = tx.send(Msg::Frame(vec![0; FRAME]));
        if let Ok(msg) = rx.try_recv() {
            let _ = helper.handle(msg);
        }
        let resumed = helper.last_frame;
        assert_eq!(
            helper.stall_event(resumed + Duration::from_millis(500)),
            None,
            "frames resumed: the next stall is 1 s after them"
        );
    }

    /// New settings reach an open session, and without one they are refused like any other command.
    #[test]
    fn settings_are_for_an_open_helper() {
        let (tx, _rx) = mpsc::channel();
        let mut helper = Helper {
            tx,
            session: None,
            last_frame: Instant::now(),
            stalled: false,
            exit_code: 0,
            dictation: None,
            dictations: 0,
            opened: None,
            muted: false,
        };
        let mut told = |session: Option<Session>| {
            helper.session = session;
            let line = r#"{"cmd":"configure","device_in":null,"device_out":null,"mode":"open_mic","silence_ms":700,"tts_url":"http://127.0.0.1:1"}"#;
            let _ = super::emitted();
            let _ = helper.handle(Msg::Cmd(crate::protocol::decode_command(line).expect("settings")));
            super::emitted()
                .into_iter()
                .filter_map(|event| match event {
                    Event::Error { kind, .. } => Some(kind),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(told(None), ["not_open"]);
        assert_eq!(
            told(Some(Session::for_test_live())),
            ["tts_down"],
            "the new service is looked at"
        );
    }

    /// A recording thrown away has its answer yet to come: it is not taken for the next one's.
    #[test]
    fn an_answer_belongs_to_its_own_recording() {
        use crate::clients::ClientError;
        use crate::dictate::Answer;
        let (tx, _rx) = mpsc::channel();
        let line =
            r#"{"device_in":null,"device_out":null,"mode":"open_mic","silence_ms":700,"stt_url":"http://127.0.0.1:1"}"#;
        let mut helper = Helper {
            tx,
            session: Some(Session::for_test_live()),
            last_frame: Instant::now(),
            stalled: false,
            exit_code: 0,
            dictation: None,
            dictations: 0,
            opened: Some(serde_json::from_str(line).expect("an open")),
            muted: false,
        };
        let _ = helper.handle(Msg::Cmd(Command::Dictate { down: true }));
        let _ = helper.handle(Msg::Cmd(Command::Discard));
        let _ = helper.handle(Msg::Cmd(Command::Dictate { down: true }));
        let _ = super::emitted();
        let _ = helper.handle(Msg::Dictated(1, Answer::Down(ClientError::Refused)));
        assert_eq!(super::emitted(), []);
        let _ = helper.handle(Msg::Dictated(2, Answer::Down(ClientError::Refused)));
        assert_eq!(super::emitted().len(), 1);
    }

    /// VM-192: with voice off the helper holds no session (so no device is open) and loads no speech model; the watchdog
    /// and the frame clock change nothing. The control: an open loads the model once, so the counter does measure a load.
    #[test]
    fn vm192_silero_not_loaded_when_off() {
        let (tx, _rx) = mpsc::channel();
        let mut helper = Helper {
            tx,
            session: None,
            dictation: None,
            dictations: 0,
            opened: None,
            muted: false,
            last_frame: Instant::now(),
            stalled: false,
            exit_code: 0,
        };
        for _ in 0..50 {
            helper.check_stall();
        }
        assert!(
            helper.session.is_none(),
            "VM-190: voice off holds no session, so no device is open"
        );
        assert_eq!(
            crate::silero::loads_on_this_thread(),
            0,
            "VM-192: the Silero model is not loaded while voice is off"
        );
        let open = crate::protocol::decode_command(
            r#"{"cmd":"open","device_in":null,"device_out":null,"mode":"open_mic","silence_ms":1000}"#,
        )
        .expect("a valid open command");
        let _ = helper.handle(Msg::Cmd(open));
        assert_eq!(
            crate::silero::loads_on_this_thread(),
            1,
            "control: an open loads the model once"
        );
    }
}
