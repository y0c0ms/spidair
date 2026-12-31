//! Hold to speak on the host's side ([`spidair_tui::voice::hold`]). With voice mode off a helper of its own records from
//! the press to the release and is gone when the words are there: nothing runs before or after. With voice mode on the
//! helper that listens already records on its open mic, so there is one recorder. The words go into the prompt either way.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::ChildStdout;
use std::sync::{Arc, PoisonError};
use std::time::Instant;

use spidair_tui::app::UiRequest;
use spidair_tui::voice::VoiceCommand;
use spidair_tui::voice::hold::{Ask, News, Report, Trouble};
use spidair_voice::config::VoiceConfig;
use spidair_voice::protocol::{Command, Event, Open, decode_event};
use tokio::sync::mpsc::UnboundedSender;

use super::{Helper, Hold, Live, Voice, helper_path, log, read_config, reap};

const NO_SERVER: &str = "Hold to speak needs a speech server: set voice.sttUrl in Settings, Voice";
const NOT_ON_WINDOWS: &str = "Hold to speak does not work on Windows yet";
const VOICE_OFF: &str = "Voice mode was turned off while you spoke: hold again";
const NO_HELPER: &str = "The voice helper spidair-voice-io is not next to spidair";
const STOPPED: &str = "The voice helper stopped";

/// What a recording needs of the session.
#[derive(Clone)]
pub(super) struct Desk {
    pub(super) ui: UnboundedSender<UiRequest>,
    pub(super) agent_dir: PathBuf,
    /// The session's name for another one that wants the microphone.
    pub(super) name: String,
}

impl Desk {
    fn report(&self, id: u32, news: News) {
        self.ui.send(UiRequest::Hold(Report { id, news })).ok();
    }
}

/// One recording with voice mode off.
pub(super) struct Dictation {
    id: u32,
    helper: Helper,
    desk: Desk,
    /// The microphone is this session's until the words are there.
    hold: Arc<Hold>,
    renewed: Instant,
}

impl Dictation {
    fn close(self) {
        let Self { mut helper, hold, .. } = self;
        helper.send(&Command::Close);
        drop(helper.stdin);
        // The hold is released once the helper has exited and given the device back.
        reap(helper.child, true, Some(hold));
    }
}

impl Voice {
    /// Where the recordings of this session belong.
    pub(super) fn set_desk(&self, desk: Desk) {
        *self.desk.lock().unwrap_or_else(PoisonError::into_inner) = Some(desk);
    }

    /// The button or the key of hold to speak, done as it is pressed.
    pub(super) fn hold(self: &Arc<Self>, ask: Ask) {
        match ask {
            Ask::Start(id) => {
                if let Some(live) = self.lock().as_mut() {
                    live.dictate(id);
                    return;
                }
                let desk = self.desk.lock().unwrap_or_else(PoisonError::into_inner).clone();
                let Some(desk) = desk else { return };
                if let Err(text) = self.record(id, &desk) {
                    desk.report(id, News::Nothing(Trouble::Other(text)));
                }
            }
            Ask::Finish => {
                self.finish_recording();
                if let Some(live) = self.lock().as_mut().filter(|live| live.hold_id.is_some()) {
                    live.helper.send(&Command::Dictate { down: false });
                }
            }
            Ask::Cancel => {
                let recording = self.dictation().take();
                if let Some(recording) = recording {
                    recording.close();
                }
                if let Some(live) = self.lock().as_mut().filter(|live| live.hold_id.is_some()) {
                    live.hold_id = None;
                    live.helper.send(&Command::Discard);
                }
            }
        }
    }

    /// The recording with voice off ends: its microphone is closed, and its words come.
    pub(super) fn finish_recording(&self) {
        if let Some(recording) = self.dictation().as_mut() {
            recording.helper.send(&Command::Dictate { down: false });
        }
    }

    fn dictation(&self) -> std::sync::MutexGuard<'_, Option<Dictation>> {
        self.dictation.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Opens the microphone for the recording `id`; `Err` says why not.
    fn record(self: &Arc<Self>, id: u32, desk: &Desk) -> Result<(), String> {
        if cfg!(windows) {
            return Err(NOT_ON_WINDOWS.to_owned());
        }
        let config = read_config(&desk.agent_dir)?;
        let stt_url = config.stt_url.clone().ok_or(NO_SERVER)?;
        let path = self.helper.clone().or_else(helper_path).ok_or(NO_HELPER)?;
        // The recording of before is over: its helper gives the microphone back first.
        let before = self.dictation().take();
        if let Some(before) = before {
            before.close();
        }
        let hold = Arc::new(Hold::take(&desk.agent_dir, desk.name.clone(), u64::from(id))?);
        let (mut helper, stdout) = Helper::spawn(&path).ok_or(NO_HELPER)?;
        log(&format!("hold to speak: helper started (pid {})", helper.child.id()));
        helper.send(&Command::Open(open_of(&config, stt_url, &desk.agent_dir)));
        *self.dictation() = Some(Dictation {
            id,
            helper,
            desk: desk.clone(),
            hold,
            renewed: Instant::now(),
        });
        let voice = Arc::clone(self);
        std::thread::spawn(move || voice.follow(id, stdout));
        Ok(())
    }

    /// Reads the helper of the recording `id` until it ends.
    fn follow(&self, id: u32, stdout: ChildStdout) {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Ok(Event::Dictation { event }) = decode_event(&line) {
                all_news_of(*event).for_each(|news| self.dictated(id, news));
            }
        }
        self.dictated(id, News::Nothing(Trouble::Other(STOPPED.to_owned())));
    }

    /// News of the recording `id`; none of one that is over. The last news ends its helper.
    fn dictated(&self, id: u32, news: News) {
        let mut guard = self.dictation();
        let Some(dictation) = guard.as_mut().filter(|d| d.id == id) else {
            return;
        };
        if beat_is_due(dictation.renewed, Instant::now()) {
            dictation.renewed = Instant::now();
            // Nobody takes it while it is renewed; after a machine's sleep somebody may have.
            if dictation.hold.renew().is_err() {
                dictation.helper.send(&Command::Dictate { down: false });
            }
        }
        let over = is_last(&news);
        if let News::Nothing(why) = &news {
            log(&format!("hold to speak: no words ({why:?})"));
        }
        dictation.desk.report(id, news);
        if over && let Some(dictation) = guard.take() {
            drop(guard);
            dictation.close();
        }
    }
}

impl Live {
    /// Records for the prompt on the open mic. A reply being read out stops: the mic would hear it.
    fn dictate(&mut self, id: u32) {
        self.stop_speech();
        self.hold_id = Some(id);
        self.helper.send(&Command::Dictate { down: true });
    }

    /// What the recording on this helper's mic says.
    pub(super) fn dictated(&mut self, event: Event) {
        let Some(id) = self.hold_id else {
            return;
        };
        for news in all_news_of(event) {
            if is_last(&news) {
                self.hold_id = None;
            }
            self.link.ui.send(UiRequest::Hold(Report { id, news })).ok();
        }
    }

    /// The helper goes: a recording on its mic has no end of its own any more.
    pub(super) fn dictation_ends(&mut self) {
        if let Some(id) = self.hold_id.take() {
            let news = News::Nothing(Trouble::Other(VOICE_OFF.to_owned()));
            self.link.ui.send(UiRequest::Hold(Report { id, news })).ok();
        }
    }
}

/// Whether the hold on the microphone, renewed at `last`, is to be renewed.
fn beat_is_due(last: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last) >= Hold::BEAT
}

fn is_last(news: &News) -> bool {
    matches!(news, News::Done(_) | News::Nothing(_))
}

/// What the helper is opened with: the microphone and the speech server of voice mode, and nothing else of it.
fn open_of(config: &VoiceConfig, stt_url: String, agent_dir: &Path) -> Open {
    Open {
        mode: "dictation".to_owned(),
        tts_url: None,
        phrase_dir: None,
        ..super::open_of(config, stt_url, String::new(), agent_dir)
    }
}

/// The news of an event of a recording's helper: before words the corrections list changed, what was heard there.
fn all_news_of(event: Event) -> impl Iterator<Item = News> {
    let corrected = match &event {
        Event::Transcript { kind, heard, .. } if kind != "partial" && !heard.is_empty() => {
            Some(News::Corrected(heard.clone()))
        }
        _ => None,
    };
    corrected.into_iter().chain(news_of(event))
}

/// An event of a recording's helper as the screen's news.
pub(super) fn news_of(event: Event) -> Option<News> {
    Some(match event {
        Event::Level { level, ms } => News::Level { level, ms },
        Event::Transcript { kind, text, .. } if kind == "partial" => News::Live(text),
        Event::Transcript { text, .. } => News::Done(text),
        Event::Notice { kind, detail } => match (kind.as_str(), detail.as_str()) {
            ("hearing", "no_sound") => News::Hearing(Some(Trouble::NoSound)),
            ("hearing", "quiet") => News::Hearing(Some(Trouble::Quiet)),
            ("hearing", _) => News::Hearing(None),
            ("ended", "longest") => News::Ended(Trouble::TooLong),
            ("ended", _) => News::Ended(Trouble::MicrophoneStopped),
            ("nothing", "no_sound") => News::Nothing(Trouble::NoSound),
            ("nothing", "no_words") => News::Nothing(Trouble::NoWords),
            ("nothing", _) => News::Nothing(Trouble::Quiet),
            ("stt_waits", why) => {
                log(&format!("hold to speak: asking again: {why}"));
                News::Waits
            }
            _ => return None,
        },
        Event::Error { kind, detail } => {
            log(&format!("hold to speak: {kind}: {detail}"));
            News::Nothing(match kind.as_str() {
                "no_input" => Trouble::NoMicrophone,
                "stt_down" => Trouble::ServiceDown,
                "stt_lost" => Trouble::NotWritten,
                _ => return None,
            })
        }
        _ => return None,
    })
}

/// Whether hold to speak can work with the settings in `agent_dir`: its button shows.
pub(super) fn ready(config: Option<&VoiceConfig>) -> bool {
    !cfg!(windows) && config.is_some_and(|config| config.stt_url.is_some())
}

/// The command of the panel, when it is one of hold to speak.
pub(super) fn ask_of(command: VoiceCommand) -> Option<Ask> {
    match command {
        VoiceCommand::Hold(ask) => Some(ask),
        _ => None,
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
