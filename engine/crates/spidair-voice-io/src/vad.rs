//! The speech segmenter (VM-11, VM-13, VM-14; design 5.1): voiced frames decide the start and the end of an utterance. The
//! frames come from the voice detector (`silero`, P3); the segmenter only counts them. Times are sample indexes at 16 kHz.

use crate::dsp::{FRAME, RATE};
use spidair_voice::transcript::Over;

/// Consecutive voiced frames that make a speech start: 5 frames, 160 ms, is at least the 150 ms of design 5.1 (VM-11).
const RUN: u64 = 5;
/// Consecutive voiced frames that end a pause: 96 ms. A step or two that sound like speech are a chair or a voice nearby;
/// somebody who goes on does it with a word (Agent Hub's rule).
const GOES_ON: u64 = 3;
/// The silence after which the sentence so far is worth recognising.
const PAUSE_MS: u64 = 256;
/// The silence after an order or a short answer.
const COMMAND_MS: u64 = 500;
/// The share of the silence of the setting, in percent, for a sentence that sounds finished and for one that does not. In
/// 20 recorded sentences the longest pause behind a text that only seemed over was 736 ms (Agent Hub, voice-mode-phone.md).
const DONE_PERCENT: u64 = 45;
const OPEN_PERCENT: u64 = 180;
/// The hard cap of an utterance (VM-14): 18 s of samples.
const CAP: u64 = 600 * RATE as u64;

/// Milliseconds of a sample index.
#[must_use]
pub(crate) fn ms_of(sample: u64) -> u64 {
    sample * 1000 / u64::from(RATE)
}

/// A segmentation decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Speech started at `onset` (sample index).
    Start { onset: u64 },
    /// Speech ended: decided at `at`, with the voiced and the audio milliseconds of the utterance.
    End { at: u64, voiced_ms: u64, audio_ms: u64 },
}

#[derive(Debug, Clone, Copy)]
enum State {
    Quiet {
        run: u64,
        onset: u64,
    },
    Speech {
        start: u64,
        /// Start of the last voiced frame: the silence window is counted from it, in whole frames.
        last_voiced: u64,
        last_end: u64,
        voiced: u64,
        /// Voiced frames in a row that may end the pause.
        again: u64,
    },
}

/// The segmenter: one state per open.
#[derive(Debug, Clone)]
pub(crate) struct Segmenter {
    silence: u64,
    state: State,
    /// How the open utterance sounds in its pause, as far as it was recognised.
    over: Over,
}

impl Segmenter {
    /// A segmenter that ends an utterance after `silence_ms` without voiced audio.
    #[must_use]
    pub(crate) fn new(silence_ms: u32) -> Self {
        Self {
            silence: u64::from(silence_ms) * u64::from(RATE) / 1000,
            state: State::Quiet { run: 0, onset: 0 },
            over: Over::Unsure,
        }
    }

    /// The setting changed: `silence_ms` from now on.
    pub(crate) fn set_silence(&mut self, silence_ms: u32) {
        self.silence = Self::new(silence_ms).silence;
    }

    /// The silence of the setting, in samples.
    pub(crate) fn silence(&self) -> u64 {
        self.silence
    }

    /// How the utterance sounds in the pause under way.
    pub(crate) fn sounds(&mut self, over: Over) {
        self.over = over;
    }

    /// The silence that ends the open utterance.
    fn limit(&self) -> u64 {
        let ms = |ms: u64| ms * u64::from(RATE) / 1000;
        let shortest = ms(PAUSE_MS) + FRAME as u64;
        match self.over {
            Over::Command => ms(COMMAND_MS).min(self.silence).max(shortest),
            Over::Done => (self.silence * DONE_PERCENT / 100).max(shortest),
            Over::Open => self.silence * OPEN_PERCENT / 100,
            Over::Unsure => self.silence,
        }
    }

    /// The voiced milliseconds of the open utterance, once it is in a pause at sample `now` that is worth a look.
    pub(crate) fn paused(&self, now: u64) -> Option<u64> {
        match self.state {
            State::Speech { last_end, voiced, .. } if ms_of(now.saturating_sub(last_end)) >= PAUSE_MS => {
                Some(ms_of(voiced))
            }
            _ => None,
        }
    }

    /// Feeds one frame that starts at sample `start`; returns the decision it causes, if any.
    ///
    /// The silence window is counted from the start of the last voiced frame: the utterance ends at the end of the frame
    /// where the window is complete (VM-13: 1000 ms after the voice, decided 1344 ms for voice ending at 320 ms). Frames
    /// are 32 ms, and the frame that holds the end of a voice counts as voiced in full; counting from its start keeps a
    /// 1000 ms gap between two voices a gap. A voiced frame that completes the window starts the next run (VM-14: the
    /// cap ends the utterance at the end of the frame where it reaches 10 min; the next frame starts a new one).
    pub(crate) fn push(&mut self, start: u64, voiced: bool) -> Option<Decision> {
        match self.state {
            State::Quiet { .. } => self.quiet(start, voiced),
            State::Speech { .. } => self.speech(start, voiced),
        }
    }

    /// One frame while an utterance is open: the silence window, the voice, and the cap.
    fn speech(&mut self, start: u64, voiced: bool) -> Option<Decision> {
        let State::Speech {
            start: began,
            last_voiced,
            last_end,
            voiced: count,
            again,
        } = self.state
        else {
            return None;
        };
        let end = start + FRAME as u64;
        if start - last_voiced >= self.limit() {
            // The window is complete: the utterance ends here, and a voiced frame starts the next one.
            self.state = State::Quiet { run: 0, onset: 0 };
            let decision = Decision::End {
                at: end,
                voiced_ms: ms_of(count),
                audio_ms: ms_of(last_end - began),
            };
            if voiced {
                self.quiet(start, voiced);
            }
            return Some(decision);
        }
        // In the middle of speech every voiced frame counts; behind a pause only a run of them ends it.
        let again = if voiced { again + 1 } else { 0 };
        let in_pause = ms_of(start.saturating_sub(last_end)) >= PAUSE_MS;
        let (count, last_voiced, last_end, again) = if voiced && (!in_pause || again >= GOES_ON) {
            (count + again * FRAME as u64, start, end, 0)
        } else {
            (count, last_voiced, last_end, again)
        };
        if end - began >= CAP {
            self.state = State::Quiet { run: 0, onset: 0 };
            return Some(Decision::End {
                at: end,
                voiced_ms: ms_of(count),
                audio_ms: ms_of(last_end - began),
            });
        }
        self.state = State::Speech {
            start: began,
            last_voiced,
            last_end,
            voiced: count,
            again,
        };
        None
    }

    /// One frame while no utterance is open: a start after RUN voiced frames in a row.
    fn quiet(&mut self, start: u64, voiced: bool) -> Option<Decision> {
        let State::Quiet { run, onset } = self.state else {
            return None;
        };
        let end = start + FRAME as u64;
        if !voiced {
            self.state = State::Quiet { run: 0, onset: 0 };
            return None;
        }
        let onset = if run == 0 { start } else { onset };
        if run + 1 < RUN {
            self.state = State::Quiet { run: run + 1, onset };
            return None;
        }
        self.state = State::Speech {
            start: onset,
            last_voiced: start,
            last_end: end,
            voiced: RUN * FRAME as u64,
            again: 0,
        };
        self.over = Over::Unsure;
        Some(Decision::Start { onset })
    }

    /// Forgets any open utterance without a decision (capture stopped: the TUI is told by an error, not by an end).
    pub(crate) fn reset(&mut self) {
        self.state = State::Quiet { run: 0, onset: 0 };
    }

    /// Closes an open utterance at sample `at` (the source stalled, the mic is muted): the utterance ends with the voiced
    /// audio it has, and the segmenter waits for a new start. None when no utterance is open. A run of voiced frames that
    /// is not a start yet is forgotten too: finished after a mute, it would reach back over what was said while muted.
    pub(crate) fn close(&mut self, at: u64) -> Option<Decision> {
        let before = std::mem::replace(&mut self.state, State::Quiet { run: 0, onset: 0 });
        let State::Speech {
            start: began,
            last_end,
            voiced: count,
            ..
        } = before
        else {
            return None;
        };
        Some(Decision::End {
            at,
            voiced_ms: ms_of(count),
            audio_ms: ms_of(last_end - began),
        })
    }
}

/// P3 red proof tests of the endpointing (VM-11, VM-13, VM-14) and its state-machine invariants (proptest). They drive
/// the segmenter with voiced flags per 32 ms frame, as Silero will feed it in P3.
#[cfg(test)]
mod p3_red {
    use super::{Decision, Segmenter};
    use crate::dsp::FRAME;
    use proptest::prelude::*;

    /// One frame of 32 ms, in milliseconds (the segmenter's clock is the sample index).
    const FRAME_MS: u64 = 32;
    /// The window of silence that ends an utterance (VM-13 default).
    const SILENCE_MS: u32 = 1000;
    /// The hard cap of an utterance (VM-14): 18 s of samples.
    const CAP_SAMPLES: u64 = 600 * 16_000;

    /// Feeds one voiced flag per frame; returns each decision with the index of the frame that caused it.
    fn run(silence_ms: u32, frames: &[bool]) -> Vec<(usize, Decision)> {
        let mut seg = Segmenter::new(silence_ms);
        frames
            .iter()
            .enumerate()
            .filter_map(|(i, &voiced)| seg.push((i * FRAME) as u64, voiced).map(|d| (i, d)))
            .collect()
    }

    fn starts(decisions: &[(usize, Decision)]) -> usize {
        decisions
            .iter()
            .filter(|(_, d)| matches!(d, Decision::Start { .. }))
            .count()
    }

    #[test]
    fn vm11_click_of_60ms_gives_no_speech_start() {
        // 60 ms is two frames of 32 ms (64 ms), then silence.
        let mut frames = vec![true; 2];
        frames.extend(vec![false; 60]);
        assert_eq!(
            starts(&run(SILENCE_MS, &frames)),
            0,
            "a 60 ms click must not start an utterance (VM-11)"
        );
    }

    /// Four voiced frames, a mute, one voiced frame: the fifth frame made a start whose onset was before the mute, and
    /// the utterance then held what was said while muted.
    #[test]
    fn a_run_of_voice_does_not_go_on_after_the_mic_was_closed() {
        let frame = FRAME as u64;
        let mut seg = Segmenter::new(SILENCE_MS);
        for i in 0..4 {
            assert_eq!(seg.push(i * frame, true), None);
        }
        for i in 4..300 {
            assert_eq!(seg.close(i * frame), None, "nothing is open");
        }
        for i in 300..304 {
            assert_eq!(seg.push(i * frame, true), None, "four frames are no start");
        }
        assert_eq!(
            seg.push(304 * frame, true),
            Some(Decision::Start { onset: 300 * frame }),
            "the start is after the mute"
        );
    }

    #[test]
    fn vm11_128ms_of_voice_gives_no_speech_start() {
        let mut frames = vec![true; 4];
        frames.extend(vec![false; 60]);
        assert_eq!(
            starts(&run(SILENCE_MS, &frames)),
            0,
            "4 frames (128 ms) is under the 150 ms of VM-11"
        );
    }

    #[test]
    fn vm11_150ms_of_voiced_frames_gives_speech_start() {
        // Five frames (160 ms) are the first count of frames that holds 150 ms; the start is decided on the fifth.
        let frames = vec![true; 5];
        let decisions = run(SILENCE_MS, &frames);
        assert!(
            decisions
                .iter()
                .any(|(i, d)| *i == 4 && matches!(d, Decision::Start { onset: 0 })),
            "150 ms of voiced frames must report speech_start on the fifth frame: {decisions:?}"
        );
    }

    #[test]
    fn vm13_700ms_pause_inside_1000ms_window_gives_no_speech_end() {
        // Voice, a 704 ms pause (22 frames), voice again: no end may be decided before the voice resumes at frame 32.
        let mut frames = vec![true; 10];
        frames.extend(vec![false; 22]);
        frames.extend(vec![true; 10]);
        frames.extend(vec![false; 40]);
        let decisions = run(SILENCE_MS, &frames);
        let early_end = decisions
            .iter()
            .find(|(i, d)| matches!(d, Decision::End { .. }) && *i < 42);
        assert!(
            early_end.is_none(),
            "a 700 ms pause inside a 1000 ms window must not end the utterance: {early_end:?}"
        );
    }

    /// The first frame at which `heard` frames of voice and then silence end, with the words `over`, at 2 s of silence.
    fn ends_after(over: super::Over) -> u64 {
        let mut seg = Segmenter::new(2000);
        for i in 0..20u64 {
            seg.push(i * FRAME as u64, true);
        }
        for i in 20..400u64 {
            if seg.paused(i * FRAME as u64).is_some() {
                seg.sounds(over);
            }
            if let Some(Decision::End { at, .. }) = seg.push(i * FRAME as u64, false) {
                return (at - 20 * FRAME as u64) / 16;
            }
        }
        panic!("it ends");
    }

    /// The silence that ends a sentence follows its words, as on Agent Hub.
    #[test]
    fn the_silence_is_shorter_for_a_finished_sentence_and_longer_for_an_open_one() {
        use super::Over;
        assert!((500..=544).contains(&ends_after(Over::Command)));
        assert!((900..=944).contains(&ends_after(Over::Done)));
        assert!((2000..=2044).contains(&ends_after(Over::Unsure)));
        assert!((3600..=3644).contains(&ends_after(Over::Open)));
    }

    /// However short the setting, the words of the pause are waited for: 256 ms and a frame.
    #[test]
    fn the_shortest_silence_still_hears_the_words_of_the_pause() {
        let mut seg = Segmenter::new(600);
        seg.sounds(super::Over::Done);
        assert_eq!(seg.limit(), 288 * 16);
        seg.sounds(super::Over::Command);
        assert_eq!(seg.limit(), 500 * 16);
    }

    /// Two frames that sound like speech, a second into the pause, are no word: the pause goes on. Three are.
    #[test]
    fn a_click_in_the_pause_does_not_begin_it_again() {
        for (click, end) in [(2, 20 + 32), (3, 20 + 16 + 3 + 31)] {
            let mut frames = vec![true; 20];
            frames.extend(vec![false; 16]);
            frames.extend(vec![true; click]);
            frames.extend(vec![false; 60]);
            let decisions = run(1000, &frames);
            let at = decisions
                .iter()
                .find(|(_, d)| matches!(d, Decision::End { .. }))
                .map(|(i, _)| *i);
            assert!(at.is_some_and(|at| at.abs_diff(end) <= 1), "{click}: {decisions:?}");
        }
    }

    #[test]
    fn vm13_speech_end_reports_the_decision_time() {
        // Voice ends at frame 9 (the frame ends at 320 ms); 1000 ms of silence after that is the decision time.
        let mut frames = vec![true; 10];
        frames.extend(vec![false; 80]);
        let decisions = run(SILENCE_MS, &frames);
        let at = decisions.iter().find_map(|(_, d)| match d {
            Decision::End { at, .. } => Some(*at),
            Decision::Start { .. } => None,
        });
        let Some(at) = at else {
            panic!("1000 ms of silence after the voice must end the utterance (VM-13)");
        };
        let voice_end_ms = 10 * FRAME_MS;
        let decided_ms = at * 1000 / 16_000;
        assert!(
            decided_ms >= voice_end_ms + 1000 && decided_ms < voice_end_ms + 1000 + FRAME_MS,
            "speech_end must come 1000 ms after the last voiced frame (decided at {decided_ms} ms, voice ended at {voice_end_ms} ms)"
        );
    }

    #[test]
    fn vm14_talk_past_the_ten_minute_cap_gives_two_utterances_first_ends_at_the_cap() {
        // 10 min and 2 s of talk, in 32 ms frames.
        let frames = vec![true; 18_813];
        let decisions = run(SILENCE_MS, &frames);
        let ends: Vec<u64> = decisions
            .iter()
            .filter_map(|(_, d)| match d {
                Decision::End { at, .. } => Some(*at * 1000 / 16_000),
                Decision::Start { .. } => None,
            })
            .collect();
        assert_eq!(
            starts(&decisions),
            2,
            "talk past the cap is two utterances: {decisions:?}"
        );
        assert_eq!(ends.len(), 1, "the first utterance ends at the cap: {ends:?}");
        assert!(
            (599_968..=600_032).contains(&ends[0]),
            "the first utterance must end at 10 min, decided at {} ms",
            ends[0]
        );
    }

    /// Frames as runs of one flag, 1 to 40 frames each: long voice, and silences that sometimes end an utterance.
    fn frames_strategy() -> impl Strategy<Value = Vec<bool>> {
        prop::collection::vec((any::<bool>(), 1usize..=40), 1..120).prop_map(|runs| {
            runs.into_iter()
                .flat_map(|(voiced, n)| std::iter::repeat_n(voiced, n))
                .collect()
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// Over random frame sequences: events alternate start and end; a start has 150 ms of voice behind it; an end
        /// (other than the cap) has 1000 ms of silence after the last voiced frame; no utterance is over 18 s.
        #[test]
        fn endpointing_state_machine_invariants(frames in frames_strategy()) {
            let decisions = run(SILENCE_MS, &frames);
            let mut expect_start = true;
            let mut onset_frame = 0usize;
            for (i, decision) in &decisions {
                match decision {
                    Decision::Start { onset } => {
                        prop_assert!(expect_start, "two speech_start without a speech_end: {decisions:?}");
                        expect_start = false;
                        onset_frame = usize::try_from(*onset).unwrap_or(usize::MAX) / FRAME;
                        prop_assert!(
                            onset_frame + 5 <= frames.len() && frames[onset_frame..onset_frame + 5].iter().all(|v| *v),
                            "speech_start at frame {onset_frame} without 150 ms of sustained voice"
                        );
                    }
                    Decision::End { .. } => {
                        prop_assert!(!expect_start, "speech_end without a speech_start: {decisions:?}");
                        expect_start = true;
                        let span = u64::try_from(i + 1 - onset_frame).unwrap_or(0) * FRAME as u64;
                        prop_assert!(span <= CAP_SAMPLES + FRAME as u64, "an utterance of {span} samples is over the 10 min cap (VM-14)");
                        // A cap end (within one frame of the cap) has no silence; any other end needs silenceMs.
                        if (span + FRAME as u64) < CAP_SAMPLES {
                            // Behind a pause, one or two voiced frames are no speech.
                            let (mut last_voiced, mut run) = (None, 0);
                            for (k, voiced) in frames.iter().enumerate().take(*i).skip(onset_frame) {
                                run = if *voiced { run + 1 } else { 0 };
                                let gap = last_voiced.map_or(0, |last| k - last - 1);
                                if *voiced && (gap < 8 || run >= 3) {
                                    last_voiced = Some(k);
                                }
                            }
                            let Some(last) = last_voiced else {
                                return Err(TestCaseError::fail("speech_end with no voiced frame in the utterance"));
                            };
                            let silent = u64::try_from(i - last).unwrap_or(0) * FRAME as u64;
                            prop_assert!(
                                silent >= 16_000,
                                "speech_end after {silent} samples of silence, under silenceMs (VM-13)"
                            );
                        }
                    }
                }
            }
        }
    }
}
