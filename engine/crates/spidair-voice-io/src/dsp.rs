//! Signal helpers of the rig: the capture clock (16 kHz, 512-sample frames), the probe tone, the TTS rate conversion and
//! the level measures. Plain f32 arithmetic on samples in -1..1.

use std::f64::consts::TAU;

/// The capture and canceller rate (16 kHz mono, VM-10).
pub(crate) const RATE: u32 = 16_000;
/// One capture frame: 512 samples, 32 ms at 16 kHz.
pub(crate) const FRAME: usize = 512;

/// The number of samples of `ms` milliseconds at the capture rate.
#[must_use]
pub(crate) fn samples_of_ms(ms: u32) -> u64 {
    u64::from(ms) * u64::from(RATE) / 1000
}

/// A sine of `freq` Hz and `amp` (0..1) for `len` samples at the capture rate.
#[must_use]
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "a sample index of a probe tone, far below 2^53; the sine is f32 by design"
)]
pub(crate) fn tone(len: usize, freq: f64, amp: f32) -> Vec<f32> {
    (0..len)
        .map(|i| amp * ((TAU * freq * i as f64) / f64::from(RATE)).sin() as f32)
        .collect()
}

/// Raw s16 little-endian bytes as samples in -1..1 (the `pcm_ref` files of the rig).
#[must_use]
pub(crate) fn s16_le_to_f32(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| f32::from(i16::from_le_bytes(*c)) / 32768.0)
        .collect()
}

/// Converts 24 kHz samples to the capture rate (linear interpolation; the ratio is 2 to 3).
#[must_use]
pub(crate) fn resample_tts_to_capture(input: &[f32]) -> Vec<f32> {
    let out_len = input.len() * 2 / 3;
    (0..out_len)
        .map(|j| {
            // Output sample j sits at input position 1.5 j; the position is kept in halves to stay integral.
            let half = 3 * j;
            let i = half / 2;
            let next = input.get(i + 1).copied().unwrap_or(0.0);
            let here = input.get(i).copied().unwrap_or(0.0);
            if half % 2 == 0 { here } else { here * 0.5 + next * 0.5 }
        })
        .collect()
}

/// The root mean square of a block (0 for an empty block).
#[must_use]
#[expect(
    clippy::cast_precision_loss,
    reason = "a frame length of at most a few thousand samples"
)]
pub(crate) fn rms(block: &[f32]) -> f32 {
    if block.is_empty() {
        return 0.0;
    }
    let sum: f32 = block.iter().map(|v| v * v).sum();
    (sum / block.len() as f32).sqrt()
}

/// Power in dB of a ratio (10 log10), with a floor so that an empty measure is finite.
#[must_use]
pub(crate) fn db(ratio: f64) -> f64 {
    10.0 * ratio.max(1e-12).log10()
}
