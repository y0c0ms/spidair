//! The end of the user's own speech while somebody else goes on (operator, 2027-01-02): the transcription service is
//! asked, as the audio runs, whether the last 1.5 s are him, and the utterance ends when no window has been him for the
//! silence window. Only a service that scores speakers is asked (its answers carry `speaker`); with any other, or no
//! verdict, the end is decided by the voice detector alone.
//!
//! Measured on 32 held-out takes of his (9 min of monologues, 40 second-voice mixtures): 1.5 s windows every 0.5 s and
//! three misses in a row cut him off 0 times; 1 s windows did.

use crate::dsp::{FRAME, RATE};
use std::collections::VecDeque;

/// The audio a verdict is about: 1.5 s.
const WINDOW: usize = RATE as usize * 3 / 2;
/// The least audio worth a verdict: 1 s.
const LEAST: usize = RATE as usize;
/// A verdict is asked for every 0.5 s.
const EVERY: u64 = RATE as u64 / 2;
/// Verdicts in a row that were not him before he may count as done.
const MISSES: u32 = 3;
/// Quiet after which whoever went on is done too: 1 s.
const GONE: u64 = RATE as u64;

/// The audio of the last window, and what the verdicts of the open utterance said.
#[derive(Debug, Default)]
pub(crate) struct HisVoice {
    pcm: VecDeque<i16>,
    /// The voice flag of each frame in `pcm`.
    voiced: VecDeque<bool>,
    /// The sample from which the next verdict may be asked.
    next: u64,
    asking: bool,
    /// The utterance the two below are about.
    utt: Option<u64>,
    /// The end of the last window that was him.
    him: Option<u64>,
    misses: u32,
    /// His turn was ended while somebody went on: what follows is theirs until a window is him, or it goes quiet.
    others: bool,
    quiet: u64,
}

impl HisVoice {
    /// One forwarded front-end frame.
    pub(crate) fn push(&mut self, frame: &[i16], voiced: bool, open: bool) {
        self.pcm.extend(frame);
        self.voiced.push_back(voiced);
        while self.pcm.len() > WINDOW {
            self.pcm.drain(..FRAME.min(self.pcm.len()));
            self.voiced.pop_front();
        }
        self.quiet = if voiced || open {
            0
        } else {
            self.quiet + frame.len() as u64
        };
        if self.quiet >= GONE {
            self.others = false;
        }
    }

    /// The mic was closed for a frame: nothing from before it is scored.
    pub(crate) fn forget(&mut self) {
        self.pcm.clear();
        self.voiced.clear();
        self.others = false;
    }

    /// The window to ask about at `now`, in the open utterance `utt`: none while one is asked, before the next is due, or
    /// when too little of it is voice.
    pub(crate) fn due(&mut self, utt: u64, now: u64) -> Option<Vec<i16>> {
        self.follow(utt);
        let voiced = self.voiced.iter().filter(|v| **v).count();
        if self.asking || now < self.next || self.pcm.len() < LEAST || voiced * 5 < self.voiced.len() * 2 {
            return None;
        }
        self.asking = true;
        self.next = now + EVERY;
        Some(self.pcm.iter().copied().collect())
    }

    /// The window of [`Self::due`] could not be sent.
    pub(crate) fn not_asked(&mut self) {
        self.asking = false;
    }

    /// The verdict on the window that ended at `at`, asked in utterance `utt`, with `open` the utterance open now and
    /// `silence` the samples of the silence setting. True when the open utterance ends now: he is done, somebody goes on.
    pub(crate) fn verdict(&mut self, utt: u64, at: u64, him: Option<bool>, open: Option<u64>, silence: u64) -> bool {
        self.asking = false;
        if open != Some(utt) {
            return false;
        }
        self.follow(utt);
        match him {
            Some(true) => {
                self.him = Some(at);
                self.misses = 0;
                self.others = false;
            }
            Some(false) => self.misses += 1,
            None => {}
        }
        // An utterance that never was him ends as it always did: the transcription side says whose it was.
        let done = self.misses >= MISSES && self.him.is_some_and(|him| at.saturating_sub(him) >= silence);
        self.others |= done;
        done
    }

    /// Whether somebody else is going on after his turn was ended.
    pub(crate) fn others(&self) -> bool {
        self.others
    }

    /// An utterance ended by silence: nobody goes on.
    pub(crate) fn fell_quiet(&mut self) {
        self.others = false;
    }

    fn follow(&mut self, utt: u64) {
        if self.utt != Some(utt) {
            self.utt = Some(utt);
            self.him = None;
            self.misses = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{HisVoice, WINDOW};
    use crate::dsp::{FRAME, RATE};

    const SECOND: u64 = RATE as u64;

    /// Feeds voice from `from` to `to`, answering each verdict that is due with `him(at)`; the end, if any.
    fn talk(voice: &mut HisVoice, utt: u64, from: u64, to: u64, him: impl Fn(u64) -> Option<bool>) -> Option<u64> {
        for at in (from..to).step_by(FRAME) {
            voice.push(&[100; FRAME], true, true);
            let Some(window) = voice.due(utt, at) else { continue };
            assert!(window.len() <= WINDOW);
            if voice.verdict(utt, at, him(at), Some(utt), 2 * SECOND) {
                return Some(at);
            }
        }
        None
    }

    #[test]
    fn the_turn_ends_the_silence_window_after_he_stops_while_somebody_goes_on() {
        let mut voice = HisVoice::default();
        let end = talk(&mut voice, 1, 0, 20 * SECOND, |at| Some(at < 5 * SECOND)).expect("it ends");
        assert!((13 * SECOND / 2..=15 * SECOND / 2).contains(&end), "{end}");
        assert!(voice.others());
    }

    #[test]
    fn one_or_two_misses_are_no_end() {
        let mut voice = HisVoice::default();
        let miss = |at: u64| Some(!(4 * SECOND..5 * SECOND).contains(&at));
        assert_eq!(talk(&mut voice, 1, 0, 20 * SECOND, miss), None);
    }

    #[test]
    fn an_utterance_that_never_was_him_and_one_without_verdicts_go_on() {
        let mut voice = HisVoice::default();
        assert_eq!(talk(&mut voice, 1, 0, 20 * SECOND, |_| Some(false)), None);
        assert_eq!(talk(&mut voice, 2, 20 * SECOND, 40 * SECOND, |_| None), None);
        // What he was in one utterance does not end the next.
        assert_eq!(talk(&mut voice, 3, 40 * SECOND, 42 * SECOND, |_| Some(true)), None);
        assert_eq!(talk(&mut voice, 4, 42 * SECOND, 60 * SECOND, |_| Some(false)), None);
    }

    #[test]
    fn the_others_are_gone_after_a_second_of_quiet_or_when_he_is_heard_again() {
        let mut voice = HisVoice::default();
        talk(&mut voice, 1, 0, 20 * SECOND, |at| Some(at < 5 * SECOND)).expect("it ends");
        talk(&mut voice, 2, 20 * SECOND, 23 * SECOND, |_| Some(true));
        assert!(!voice.others(), "heard again");
        talk(&mut voice, 2, 23 * SECOND, 40 * SECOND, |_| Some(false)).expect("it ends");
        for _ in 0..=(RATE as usize / FRAME) {
            voice.push(&[0; FRAME], false, false);
        }
        assert!(!voice.others(), "quiet");
    }
}
