//! Whether the user speaks while other programs play something that holds no voice (music). The echo canceller damages his
//! voice there, and what is left is often not taken for one: over music 49 of 78 words were heard behind it and 77 from
//! the mic before it (2026-12-29). So the mic before the canceller is listened to, for as long as no voice is in what is
//! played: a voice in that mic is then his. Over a podcast it would be the podcast's.
//!
//! The detector gets the mic as it is, not cleaned as for the canceller's side: the noise suppressor makes a voice of a loud
//! piano, and the recogniser made "I'm going to go to the next one." of that. As it is, 200 s of the piano held 9 voiced
//! frames at the most, at any loudness, and all of the user's sentences were found over it (2026-12-29). What the canceller
//! leaves cannot tell the two apart: over loud music it takes his voice away too.

use crate::dsp::FRAME;
use crate::silero::{Detector, THRESHOLD};

/// What is played holds no voice when none was in it for this many frames (2 s): a speaker's pauses are shorter.
const NO_VOICE: u32 = 62;
/// This many voiced frames in a row are a voice in what is played. A note is taken for one now and then.
const VOICE: u32 = 3;
/// The other programs are done this many frames after their last sound (1 s): the room and the mic are behind it.
const SILENT: u32 = 31;

/// See the module.
#[derive(Debug, Default)]
pub(crate) struct Ear {
    detectors: Option<Detectors>,
    /// Frames since something was played, and since a voice was in it.
    since_sound: u32,
    since_voice: u32,
    /// Voiced frames of it in a row.
    run: u32,
    hears: bool,
}

#[derive(Debug)]
struct Detectors {
    played: Detector,
    mic: Detector,
}

impl Ear {
    /// An ear whose detectors are of the model of `detector`.
    pub(crate) fn new(detector: &Detector) -> Self {
        Self {
            detectors: Some(Detectors {
                played: detector.another(),
                mic: detector.another(),
            }),
            since_sound: SILENT,
            ..Self::default()
        }
    }

    /// A frame of what the other programs play; `sounds`: it is loud enough to be heard.
    pub(crate) fn played(&mut self, frame: &[i16], sounds: bool) {
        self.since_sound = if sounds { 0 } else { self.since_sound.saturating_add(1) };
        if self.is_silent() {
            // The next thing that plays may begin with a voice.
            (self.since_voice, self.run, self.hears) = (0, 0, false);
            return;
        }
        let Some(detectors) = self.detectors.as_mut() else {
            return;
        };
        self.run = if voiced(&mut detectors.played, &samples(frame)) {
            self.run + 1
        } else {
            0
        };
        self.since_voice = if self.run >= VOICE {
            0
        } else {
            self.since_voice.saturating_add(1)
        };
    }

    /// A frame of the mic before the canceller.
    pub(crate) fn mic(&mut self, frame: &[i16]) {
        if self.is_silent() {
            return;
        }
        let Some(detectors) = self.detectors.as_mut() else {
            return;
        };
        // Both run on, so they are at work when they are asked. A single voiced frame of what is played closes this one at
        // once: it may be a voice that begins.
        let voiced = voiced(&mut detectors.mic, &samples(frame));
        self.hears = voiced && self.since_voice >= NO_VOICE && self.run == 0;
    }

    /// Test only: say whether the user was heard in the last frame.
    #[cfg(test)]
    pub(crate) fn hears_for_test(&mut self, hears: bool) {
        self.hears = hears;
    }

    /// The mic is closed.
    pub(crate) fn close(&mut self) {
        self.hears = false;
    }

    /// Whether the user spoke in the last frame.
    pub(crate) fn hears(&self) -> bool {
        self.hears
    }

    fn is_silent(&self) -> bool {
        self.since_sound >= SILENT
    }
}

fn samples(frame: &[i16]) -> Vec<f32> {
    let mut samples: Vec<f32> = frame.iter().map(|v| f32::from(*v) / 32768.0).collect();
    samples.resize(FRAME, 0.0);
    samples
}

fn voiced(detector: &mut Detector, frame: &[f32]) -> bool {
    detector.probability(frame).is_ok_and(|p| p >= THRESHOLD)
}

#[cfg(test)]
mod tests {
    use super::{Ear, NO_VOICE};
    use crate::dsp::FRAME;
    use crate::silero::Detector;
    use crate::synth::vowel_train;

    /// `n` frames in which `played` is played and the mic hears `mic`: in which of them the user speaks.
    fn listen_to(ear: &mut Ear, n: usize, played: &[i16], mic: &[i16]) -> Vec<bool> {
        let frame = |audio: &[i16], i: usize| -> Vec<i16> {
            (0..FRAME).map(|k| audio[(i * FRAME + k) % audio.len()]).collect()
        };
        let hears = |i| {
            let sound = frame(played, i);
            ear.played(&sound, sound.iter().any(|v| *v != 0));
            ear.mic(&frame(mic, i));
            ear.hears()
        };
        (0..n).map(hears).collect()
    }

    fn listen(ear: &mut Ear, n: usize, played: &[i16], mic: &[i16]) -> usize {
        listen_to(ear, n, played, mic)
            .into_iter()
            .filter(|hears| *hears)
            .count()
    }

    /// A chord that swells and fades.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        reason = "a test tone"
    )]
    fn music() -> Vec<i16> {
        let note = |i: usize, hz: f32| (i as f32 * hz * std::f32::consts::TAU / 16_000.0).sin();
        (0..64_000)
            .map(|i| ((note(i, 220.0) + note(i, 330.0) + note(i, 440.0)) * 2500.0 * (1.0 + note(i, 0.5) * 0.5)) as i16)
            .collect()
    }

    #[test]
    fn the_user_is_heard_over_music_and_a_podcast_is_not_taken_for_him() {
        let (voice, music, silence) = (vowel_train(4000, 5), music(), vec![0; FRAME]);
        let ear = || Ear::new(&Detector::new().unwrap());
        let before = usize::try_from(NO_VOICE).unwrap() + 8;
        let mut over_music = ear();
        assert_eq!(listen(&mut over_music, before, &music, &music), 0, "nobody speaks");
        let heard = listen(&mut over_music, 100, &music, &voice);
        assert!(heard > 50, "{heard} of 100 frames");
        over_music.close();
        assert!(!over_music.hears());
        listen(&mut over_music, 40, &music, &music);
        // Nobody speaks, and what is played begins to: that is known before five frames in a row make an utterance of it.
        let taken = listen_to(&mut over_music, 100, &voice, &voice);
        assert!(
            !taken.windows(5).any(|five| five.iter().all(|hears| *hears)),
            "{taken:?}"
        );
        assert_eq!(listen(&mut ear(), 200, &voice, &voice), 0, "a podcast from the start");
        let mut quiet = ear();
        assert_eq!(
            listen(&mut quiet, 200, &silence, &voice),
            0,
            "the canceller's side hears him then"
        );
        listen(&mut quiet, before, &music, &music);
        assert!(listen(&mut quiet, 20, &music, &voice) > 0);
        listen(&mut quiet, 40, &silence, &voice);
        assert!(!quiet.hears(), "the music ended");
        assert_eq!(listen(&mut quiet, 40, &voice, &voice), 0, "and a podcast began");
    }
}
