//! Hold to speak: hold the button by the prompt or the key, speak, let go, and the words stand in the prompt at the
//! cursor, to be read and sent by the user. It is the microphone button of Agent Hub's chat in its hold mode, with its
//! words. This module is the state alone: what is held, what the terminal says about it, and what the host's recording
//! reports. The app ([`crate::app`]) feeds it events and carries out its [`Ask`]s.
//!
//! What a terminal says about a held key differs. With kitty's keyboard protocol (and on a Windows console) letting go is
//! an event. Without it a held key is a row of presses, by the keyboard's repeat, and letting go is the end of that row; a
//! single press starts, and the next one stops. All of it is one rule here, so nothing has to be asked of the terminal: a
//! release always ends it; a press that comes alone ends it; a row of presses holds it, and its end ends it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::strip::quoted;
use crossterm::event::{KeyCode, KeyEventKind};
use ratatui::layout::{Position, Rect};

/// Two presses closer together than this are the keyboard's repeat, not a finger.
const REPEAT_GAP: Duration = Duration::from_millis(250);
/// The row of presses has ended in a terminal that reports no release: the key is up.
const ROW_ENDS: Duration = Duration::from_millis(700);
/// The same in a terminal that reports releases: the release was lost.
const RELEASE_LOST: Duration = Duration::from_secs(3);
/// Shorter than this is a click, not a hold.
const TOO_SHORT: Duration = Duration::from_millis(300);
/// How far the pointer may slide off the button before that counts as letting go (columns, rows): about what a finger
/// may on the phone.
const SLIDE: (u16, u16) = (2, 1);
/// The levels the meter shows.
pub const METER: usize = 12;

/// What the host is asked to do with the microphone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// Open the microphone. The number comes back with every [`Report`] of this recording.
    Start(u32),
    /// The user let go: write the recording down.
    Finish,
    /// The user threw the recording away.
    Cancel,
}

/// What the host says about the recording with the number `id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The number of the [`Ask::Start`] it answers.
    pub id: u32,
    /// What happened.
    pub news: News,
}

/// What happened to a recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum News {
    /// How loud it is (0 to 100) and how long it is, in milliseconds. The first one: the microphone is open.
    Level {
        /// The meter's height.
        level: u8,
        /// The length so far.
        ms: u64,
    },
    /// The words so far.
    Live(String),
    /// Why nothing is heard, while it goes on; `None`: something is heard again.
    Hearing(Option<Trouble>),
    /// It stopped by itself; what was said is being written down.
    Ended(Trouble),
    /// The speech service does not take it yet; it is asked again.
    Waits,
    /// The corrections list changed the words that come next: what it replaced, as it was heard.
    Corrected(Vec<String>),
    /// The words.
    Done(String),
    /// There are none, and why.
    Nothing(Trouble),
}

/// Why there are no words, or why a recording stopped by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trouble {
    /// Nothing but zeros comes from the microphone.
    NoSound,
    /// The microphone works, but nobody is heard.
    Quiet,
    /// There was sound, but no words.
    NoWords,
    /// It let go at once.
    TooShort,
    /// The microphone does not open.
    NoMicrophone,
    /// The microphone stopped in the middle.
    MicrophoneStopped,
    /// The longest recording.
    TooLong,
    /// The speech service does not answer (before anything was said).
    ServiceDown,
    /// The speech service did not take the recording.
    NotWritten,
    /// The user left the terminal's window.
    Left,
    /// Not a trouble, but to be read: the corrections list replaced these in the words now in the prompt.
    Corrected(Vec<String>),
    /// Something else, in the host's words.
    Other(String),
}

impl Trouble {
    /// The title and what to do about it, in the words of Agent Hub's chat where it has them.
    #[must_use]
    pub fn words(&self) -> (String, &'static str) {
        let (title, detail) = match self {
            Self::NoSound => (
                "No sound comes from the microphone",
                "Is it muted, or is another one the default?",
            ),
            Self::Quiet => ("I hear almost nothing", "Speak closer to the microphone."),
            Self::NoWords => (
                "No words were understood",
                "There was sound, but no speech in it. Speak closer to the microphone.",
            ),
            Self::TooShort => ("Hold it while you speak", "Then let go, and the words stand here."),
            Self::NoMicrophone => (
                "The microphone does not open",
                "Is one connected, and set in Settings, Voice?",
            ),
            Self::MicrophoneStopped => ("The microphone stopped", "The words up to there are kept."),
            Self::TooLong => (
                "Five minutes is the longest",
                "The words up to there are kept. Hold again to go on.",
            ),
            Self::ServiceDown => ("The speech server does not answer", "See Settings, Voice."),
            Self::NotWritten => (
                "The speech server did not write it down",
                "See Settings, Voice, then say it again.",
            ),
            Self::Left => ("You left the window", "The words up to there are kept."),
            Self::Corrected(was) => {
                let detail = "Your corrections list changed it: check it.";
                return (format!("Heard {}", quoted(was)), detail);
            }
            Self::Other(text) => return (text.clone(), ""),
        };
        (title.to_owned(), detail)
    }
}

/// What holds the recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    /// The key with this code. Its modifiers may be let go first.
    Key(KeyCode),
    /// The button, at this place.
    Button(Rect),
}

/// Where a recording is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    /// Nothing is recorded.
    #[default]
    Idle,
    /// The microphone is being opened.
    Starting,
    /// It records.
    Recording,
    /// The words are being written down.
    Writing,
}

/// The state of hold to speak.
#[derive(Debug, Clone, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about the key and the terminal, not a state machine"
)]
pub struct Hold {
    phase: Phase,
    held: Option<Held>,
    id: u32,
    pressed: Option<Instant>,
    /// The last press or repeat of the key.
    last_press: Option<Instant>,
    /// The key repeats.
    row: bool,
    /// Another key was pressed after the last repeat, which ends the keyboard's row.
    row_broken: bool,
    /// A press that came alone so far: at this time it was the second press of a tap.
    second_tap: Option<Instant>,
    /// This terminal has reported a release.
    releases: bool,
    ms: u64,
    levels: VecDeque<u8>,
    live: String,
    trouble: Option<Trouble>,
    waits: bool,
    /// The [`News::Corrected`] of this recording, kept beside what else is said after it.
    was: Vec<String>,
    /// What is said after a recording, until the next key.
    message: Option<Trouble>,
}

impl Hold {
    /// Where the recording is.
    #[must_use]
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Whether the microphone is open or about to be.
    #[must_use]
    pub fn is_open(&self) -> bool {
        matches!(self.phase, Phase::Starting | Phase::Recording)
    }

    /// Whether something of it is on screen: a recording, or what was said about the last one.
    #[must_use]
    pub fn shows(&self) -> bool {
        self.phase != Phase::Idle || self.message.is_some()
    }

    /// The length so far, in milliseconds.
    #[must_use]
    pub fn ms(&self) -> u64 {
        self.ms
    }

    /// The last levels, the newest at the end.
    pub fn levels(&self) -> impl ExactSizeIterator<Item = u8> + '_ {
        self.levels.iter().copied()
    }

    /// What the corrections list replaced in the words of the last recording, as [`Self::trouble`] may not say it.
    pub(super) fn was(&self) -> &[String] {
        &self.was
    }

    /// The words so far.
    #[must_use]
    pub fn live(&self) -> &str {
        &self.live
    }

    /// Why nothing is heard, or what the last recording ended with.
    #[must_use]
    pub fn trouble(&self) -> Option<&Trouble> {
        self.trouble.as_ref().or(self.message.as_ref())
    }

    /// The speech service does not take the recording yet.
    #[must_use]
    pub fn waits(&self) -> bool {
        self.waits
    }

    /// Whether it is held by the button.
    #[must_use]
    pub fn by_button(&self) -> bool {
        matches!(self.held, Some(Held::Button(_)))
    }

    /// Whether letting go ends it: always for the button; for the key when the terminal reports releases, or the key
    /// repeats. Else the next press does.
    #[must_use]
    pub fn ends_on_release(&self) -> bool {
        self.by_button() || self.releases || self.row
    }

    /// Any release seen: this terminal reports them.
    pub fn release_seen(&mut self) {
        self.releases = true;
    }

    /// The user goes on: what was said about the last recording goes.
    pub fn clear_message(&mut self) -> bool {
        self.message.take().is_some()
    }

    /// The button at `button` was pressed.
    pub fn press_button(&mut self, button: Rect, now: Instant) -> Option<Ask> {
        self.start(Held::Button(button), now)
    }

    fn start(&mut self, held: Held, now: Instant) -> Option<Ask> {
        // While the last one is written down a press is not a new one, as in the app.
        if self.phase != Phase::Idle {
            return None;
        }
        *self = Self {
            phase: Phase::Starting,
            held: Some(held),
            id: self.id.wrapping_add(1),
            pressed: Some(now),
            last_press: Some(now),
            releases: self.releases,
            ..Self::default()
        };
        Some(Ask::Start(self.id))
    }

    /// The pointer moved to `at` with the button down: far off the button is letting go.
    pub fn slide(&mut self, at: Position, now: Instant) -> Option<Ask> {
        let Some(Held::Button(r)) = self.held else { return None };
        let inside =
            at.x + SLIDE.0 >= r.x && at.x < r.right() + SLIDE.0 && at.y + SLIDE.1 >= r.y && at.y < r.bottom() + SLIDE.1;
        if inside { None } else { self.let_go(now) }
    }

    /// The mouse button went up, or a new press says that it did.
    pub fn release_button(&mut self, now: Instant) -> Option<Ask> {
        if self.by_button() { self.let_go(now) } else { None }
    }

    /// Whether `code` is the key that holds the recording.
    #[must_use]
    pub fn is_held_key(&self, code: KeyCode) -> bool {
        self.held == Some(Held::Key(code))
    }

    /// The hold key: its press, its repeat and its release.
    pub fn key(&mut self, code: KeyCode, kind: KeyEventKind, now: Instant) -> Option<Ask> {
        if kind == KeyEventKind::Release {
            self.releases = true;
            return if self.is_held_key(code) { self.let_go(now) } else { None };
        }
        // The key of a recording that ended by itself, and no release came: this press is a new one.
        let stale = self.phase == Phase::Idle
            && self
                .last_press
                .is_none_or(|last| now.saturating_duration_since(last) > ROW_ENDS);
        if !self.is_held_key(code) || stale {
            // A repeat of a key whose recording is over starts none.
            return if kind == KeyEventKind::Press {
                self.start(Held::Key(code), now)
            } else {
                None
            };
        }
        let gap = self
            .last_press
            .map_or(Duration::MAX, |last| now.saturating_duration_since(last));
        self.last_press = Some(now);
        if kind == KeyEventKind::Repeat || gap <= REPEAT_GAP {
            self.row = true;
            self.row_broken = false;
            self.second_tap = None;
        } else {
            // The first repeat comes as late as a second tap: the next one, or none, tells them apart.
            self.second_tap = Some(now + REPEAT_GAP);
        }
        None
    }

    /// Another key was pressed: the keyboard repeats that one now.
    pub fn other_key(&mut self) {
        self.row_broken = true;
    }

    /// The window lost the focus: a release would not be seen any more.
    pub fn left(&mut self, now: Instant) -> Option<Ask> {
        let ask = self.let_go(now);
        if ask == Some(Ask::Finish) {
            self.trouble = Some(Trouble::Left);
        }
        ask
    }

    fn let_go(&mut self, now: Instant) -> Option<Ask> {
        self.held = None;
        self.second_tap = None;
        if !self.is_open() {
            return None;
        }
        let held_for = self
            .pressed
            .map_or(Duration::ZERO, |pressed| now.saturating_duration_since(pressed));
        if self.phase == Phase::Starting || held_for < TOO_SHORT {
            self.over(Some(Trouble::TooShort));
            return Some(Ask::Cancel);
        }
        self.finish();
        Some(Ask::Finish)
    }

    fn finish(&mut self) {
        self.phase = Phase::Writing;
        self.trouble = None;
    }

    fn over(&mut self, message: Option<Trouble>) {
        // The key may still be down (a recording that ended by itself): its repeats start no new one.
        *self = Self {
            held: self.held,
            id: self.id,
            releases: self.releases,
            last_press: self.last_press,
            message,
            ..Self::default()
        };
    }

    /// Esc: the recording is thrown away. `None` when there is none.
    pub fn cancel(&mut self) -> Option<Ask> {
        if self.phase == Phase::Idle {
            return None;
        }
        self.over(None);
        Some(Ask::Cancel)
    }

    /// When [`Self::tick`] has something to do. Nothing without a key held: an idle one asks for no wake-up.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        [self.second_tap, self.row_ends()].into_iter().flatten().min()
    }

    fn row_ends(&self) -> Option<Instant> {
        if !self.row || !matches!(self.held, Some(Held::Key(_))) || (self.releases && self.row_broken) {
            return None;
        }
        let quiet = if self.releases { RELEASE_LOST } else { ROW_ENDS };
        self.last_press.map(|last| last + quiet)
    }

    /// The clock: the end of a row of presses, and a second press that stayed alone.
    pub fn tick(&mut self, now: Instant) -> Option<Ask> {
        if self.deadline().is_some_and(|at| now >= at) {
            self.row = false;
            return self.let_go(now);
        }
        None
    }

    /// What the host says. The words for the prompt, when there are some.
    pub fn report(&mut self, report: Report) -> Option<String> {
        if report.id != self.id || self.phase == Phase::Idle {
            return None;
        }
        match report.news {
            News::Level { level, ms } => {
                if self.phase == Phase::Starting {
                    self.phase = Phase::Recording;
                }
                self.ms = ms;
                if self.levels.len() == METER {
                    self.levels.pop_front();
                }
                self.levels.push_back(level);
            }
            News::Live(text) => self.live = text,
            News::Hearing(trouble) => self.trouble = trouble,
            News::Ended(trouble) => {
                self.finish();
                self.trouble = Some(trouble);
            }
            News::Waits => self.waits = true,
            News::Corrected(was) => self.was = was,
            News::Done(text) => {
                // Why it ended by itself stays to be read, beside the words; else what was corrected.
                let was = std::mem::take(&mut self.was);
                let corrected = (!was.is_empty()).then(|| Trouble::Corrected(was.clone()));
                self.over(self.trouble.clone().or(corrected));
                self.was = was;
                return Some(text);
            }
            News::Nothing(trouble) => {
                // The live words are better than nothing when the speech server is gone.
                let live = std::mem::take(&mut self.live);
                let keep = matches!(trouble, Trouble::NotWritten | Trouble::ServiceDown | Trouble::Other(_));
                self.over(Some(trouble));
                return (keep && !live.is_empty()).then_some(live);
            }
        }
        None
    }
}

/// `text` as it goes into the prompt between `before` and `after` the cursor: with the mark that a recogniser wrote it
/// (the agent then allows for a wrong word), and a space on each side that touches a word.
#[must_use]
pub fn for_prompt(before: &str, text: &str, after: &str) -> String {
    let touches = |c: Option<char>| c.is_some_and(|c| !c.is_whitespace());
    let lead = if touches(before.chars().next_back()) { " " } else { "" };
    let tail = if touches(after.chars().next()) { " " } else { "" };
    format!("{lead}[TRANSCRIBED] {text}{tail}")
}

#[cfg(test)]
#[path = "hold_tests.rs"]
mod tests;
