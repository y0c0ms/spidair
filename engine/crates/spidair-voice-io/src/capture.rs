//! The capture front end (design 5.1, VM-10): 16 kHz mono frames of 32 ms, a high-pass filter and a noise suppressor, and no
//! automatic gain control before voice detection.
//!
//! The noise suppressor is nnnoiseless (BSD-3-Clause, a port of Xiph's `RNNoise`; the choice and its licence are in the
//! change record). It works on 10 ms frames at 48 kHz, so the 16 kHz samples are repeated three times up, denoised, and
//! averaged back down. The output is delayed by `LATENCY` samples and keeps the length of the input: each call returns as
//! many samples as it was given, the first `LATENCY` of them silence.

use nnnoiseless::DenoiseState;
use std::collections::VecDeque;

/// The capture rate (VM-10).
const RATE_HZ: u32 = 16_000;
/// One capture frame, in milliseconds (VM-10).
const FRAME_MS: u32 = 32;
/// The high-pass corner in Hz: below the voice band, above the room's rumble.
const HIGH_PASS_HZ: f32 = 80.0;
/// Upsampling factor from 16 kHz to the 48 kHz the suppressor runs at.
const UP: usize = 3;
/// `UP` as a float, for the mean of a triple.
const UP_F: f32 = 3.0;
/// The capture rate as a float (the high-pass coefficients).
const RATE_F: f32 = 16_000.0;
/// The suppressor's frame at 48 kHz: 480 samples, 10 ms.
const DENOISE: usize = nnnoiseless::FRAME_SIZE;
/// The output delay: one capture frame (32 ms), which covers the suppressor's own delay.
pub(crate) const LATENCY: usize = 512;
/// The suppressor reads samples in the 16-bit range (`RNNoise`'s convention).
const SCALE: f32 = 32_768.0;

/// What the front end does to the audio, as it is built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the front end's switches, as VM-10 names them"
)]
pub struct FrontSettings {
    /// Sample rate in Hz.
    pub rate_hz: u32,
    /// Frame length in milliseconds.
    pub frame_ms: u32,
    /// Whether the front end has one channel.
    pub mono: bool,
    /// Whether noise suppression is on.
    pub noise_suppression: bool,
    /// Whether the high-pass filter is on.
    pub high_pass: bool,
    /// Whether automatic gain control is on (it must be off before voice detection).
    pub agc: bool,
}

/// A second-order high-pass (RBJ cookbook, direct form I), one per channel.
#[derive(Debug, Clone, Copy)]
struct HighPass {
    b: [f32; 3],
    a: [f32; 2],
    x: [f32; 2],
    y: [f32; 2],
}

impl HighPass {
    fn new(cutoff_hz: f32, rate_hz: f32) -> Self {
        let w0 = std::f32::consts::TAU * cutoff_hz / rate_hz;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * std::f32::consts::FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        // The RBJ high-pass numerator b0 = (1 + cos) / 2 (the midpoint of 1 and cos).
        let b0 = f32::midpoint(1.0, cos);
        Self {
            b: [b0 / a0, -2.0 * b0 / a0, b0 / a0],
            a: [-2.0 * cos / a0, (1.0 - alpha) / a0],
            x: [0.0; 2],
            y: [0.0; 2],
        }
    }

    fn step(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.b[1] * self.x[0] + self.b[2] * self.x[1]
            - self.a[0] * self.y[0]
            - self.a[1] * self.y[1];
        self.x = [x, self.x[0]];
        self.y = [y, self.y[0]];
        y
    }
}

/// The capture front end: the high-pass, then the suppressor, with the output delay.
pub struct FrontEnd {
    high_pass: HighPass,
    suppressor: Box<DenoiseState<'static>>,
    /// 48 kHz samples (in the 16-bit range) waiting for a whole suppressor frame.
    pending: Vec<f32>,
    /// Denoised 16 kHz samples (in -1..1) waiting to be returned, starting with the `LATENCY` silence.
    out: VecDeque<f32>,
}

impl FrontEnd {
    /// A front end for 16 kHz mono capture.
    #[must_use]
    pub fn new() -> Self {
        Self {
            high_pass: HighPass::new(HIGH_PASS_HZ, RATE_F),
            suppressor: DenoiseState::new(),
            pending: Vec::with_capacity(DENOISE * 2),
            out: VecDeque::from(vec![0.0; LATENCY]),
        }
    }

    /// The settings the front end runs with.
    #[must_use]
    pub fn settings(&self) -> FrontSettings {
        FrontSettings {
            rate_hz: RATE_HZ,
            frame_ms: FRAME_MS,
            mono: true,
            noise_suppression: true,
            high_pass: true,
            agc: false,
        }
    }

    /// Runs one frame through the front end; returns as many samples as were given (see the module note on the delay).
    pub fn process(&mut self, frame: &[f32]) -> Vec<f32> {
        for &sample in frame {
            let filtered = self.high_pass.step(sample) * SCALE;
            self.pending.extend(std::iter::repeat_n(filtered, UP));
        }
        while self.pending.len() >= DENOISE {
            let chunk: Vec<f32> = self.pending.drain(..DENOISE).collect();
            let mut clean = [0.0f32; DENOISE];
            let _vad = self.suppressor.process_frame(&mut clean, &chunk);
            for triple in clean.as_chunks::<UP>().0 {
                let mean = triple.iter().sum::<f32>() / (UP_F * SCALE);
                self.out.push_back(mean);
            }
        }
        (0..frame.len()).map(|_| self.out.pop_front().unwrap_or(0.0)).collect()
    }
}

impl std::fmt::Debug for FrontEnd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrontEnd")
            .field("pending", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl Default for FrontEnd {
    fn default() -> Self {
        Self::new()
    }
}
