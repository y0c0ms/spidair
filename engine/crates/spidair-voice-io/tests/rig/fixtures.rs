//! Synthetic fixtures for the rig tests (design 19.2, 19.6). Every clip is generated here or in the helper's `synth` module:
//! nothing is recorded and nothing is played. The speech-like signal is a formant vowel train, a stand-in for a voice.

use std::f64::consts::TAU;
use std::path::{Path, PathBuf};

/// The capture rate (16 kHz mono, VM-10).
pub(crate) const RATE: u32 = 16_000;
/// The TTS rate of the playback path (24 kHz, design 5.2).
pub(crate) const TTS_RATE: u32 = 24_000;

/// The number of samples of `ms` milliseconds at `rate`.
#[must_use]
pub(crate) fn samples_for(rate: u32, ms: u32) -> usize {
    usize::try_from(u64::from(rate) * u64::from(ms) / 1000).expect("a clip length fits in usize")
}

/// A deterministic pseudo-random source in -1..1 (no rand dependency).
struct Lcg(u64);

impl Lcg {
    #[expect(
        clippy::cast_precision_loss,
        reason = "a 53-bit integer scaled to -1..1 for a test signal"
    )]
    fn next_unit(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }
}

/// Full scale -1..1 as a 16-bit sample.
#[expect(clippy::cast_possible_truncation, reason = "clamped to the 16-bit range first")]
fn to_i16(v: f64) -> i16 {
    (v.clamp(-1.0, 1.0) * f64::from(i16::MAX)).round() as i16
}

/// Room noise of `ms` milliseconds with the given RMS (0.0056 is -45 dBFS, the VM-10 quiet room).
#[must_use]
pub(crate) fn room_noise(ms: u32, rms: f64, seed: u64) -> Vec<i16> {
    let mut rng = Lcg(seed);
    // A uniform -1..1 source has an RMS of 1/sqrt(3).
    let amp = rms * 3f64.sqrt();
    (0..samples_for(RATE, ms))
        .map(|_| to_i16(rng.next_unit() * amp))
        .collect()
}

/// A voice-like signal at 16 kHz: a formant vowel train (`spidair_voice_io::synth`), which the voice detector reads as
/// speech. A stand-in for a voice, not a recording (the P2 amplitude-modulated tone is not classified as speech by Silero).
#[must_use]
pub(crate) fn speech_like(ms: u32, seed: u64) -> Vec<i16> {
    spidair_voice_io::synth::vowel_train(ms, seed)
}

/// The same signal at `rate` and `amp` (0..1 of full scale).
#[must_use]
pub(crate) fn speech_like_at(rate: u32, ms: u32, seed: u64, amp: f64) -> Vec<i16> {
    let mut rng = Lcg(seed);
    let rate_f = f64::from(rate);
    (0..samples_for(rate, ms))
        .map(|i| {
            #[expect(clippy::cast_precision_loss, reason = "a sample index of a test clip")]
            let t = i as f64 / rate_f;
            let env = 0.5 + 0.5 * (TAU * 4.0 * t).sin();
            to_i16(amp * env * (TAU * 150.0 * t).sin() + 0.05 * amp * rng.next_unit() * env)
        })
        .collect()
}

/// Concatenates clips.
#[must_use]
pub(crate) fn concat(parts: &[Vec<i16>]) -> Vec<i16> {
    parts.iter().flatten().copied().collect()
}

/// Raw s16 little-endian bytes (the `pcm_ref` files of the rig).
#[must_use]
pub(crate) fn pcm_bytes(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// Writes a mono 16-bit WAV and returns its path.
pub(crate) fn write_wav(path: &Path, samples: &[i16], rate: u32) -> PathBuf {
    let data_len = u32::try_from(samples.len() * 2).expect("a clip fits a WAV");
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, out).expect("write a fixture WAV");
    path.to_path_buf()
}
