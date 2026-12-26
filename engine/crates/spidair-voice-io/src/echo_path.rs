//! The simulated echo path of the rig (design 19.2): the reference the rig played, through a synthetic room, back into the
//! microphone. Direct path 4 ms at 0.5; reflections at 15, 27 and 40 ms at 0.2, 0.15 and 0.1; a diffuse tail from 40 ms
//! with 350 ms RT60 at -12 dB; a playback latency of 40 ms; a clock drift of 50 ppm; pink room noise at -45 dBFS. The
//! tail is white noise shaped by the decay (a synthetic room, not a recording).

use crate::dsp::RATE;

/// Playback latency: 40 ms.
const LATENCY: usize = 640;
/// The first tap of the room, the direct path at 4 ms after the latency.
const FIRST: usize = LATENCY + 64;
/// The tail starts at 40 ms after the latency.
const TAIL_START: usize = LATENCY + 640;
/// The tail lasts until it has decayed 60 dB: 350 ms.
const TAIL_LEN: usize = 5600;
/// The response length.
const LEN: usize = TAIL_START + TAIL_LEN;
/// Clock drift between the reference and the capture: 50 ppm.
const DRIFT: f64 = 50e-6;
/// Room noise: -45 dBFS RMS.
const ROOM_RMS: f32 = 0.005_6;

/// The linear gain of a level in dB.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a room gain, narrowed to the f32 response"
)]
fn gain_of(gain_db: f64) -> f32 {
    10f64.powf(gain_db / 20.0) as f32
}

/// The per-sample decay of the tail: 60 dB in 350 ms.
#[expect(clippy::cast_possible_truncation, reason = "a decay constant, narrowed to f32")]
fn decay_per_sample() -> f32 {
    (1000f64.ln() / (0.35 * f64::from(RATE))) as f32
}

/// The age of a tail tap in samples, as f32.
#[expect(clippy::cast_precision_loss, reason = "a tap index of at most a few thousand")]
fn age_of(k: usize) -> f32 {
    (k - TAIL_START) as f32
}

/// The RMS of the pink noise before scaling.
#[expect(clippy::cast_possible_truncation, reason = "a level, narrowed to f32")]
fn rms_of(mean_square: f64) -> f32 {
    mean_square.sqrt() as f32
}

/// The room's impulse response (the latency included), at the given gain in dB.
fn response(gain_db: f64, seed: u64) -> Vec<f32> {
    let gain = gain_of(gain_db);
    let mut h = vec![0.0f32; LEN];
    for (at, g) in [
        (LATENCY + 64, 0.5f32),
        (LATENCY + 240, 0.2),
        (LATENCY + 432, 0.15),
        (LATENCY + 640, 0.1),
    ] {
        h[at] = g * gain;
    }
    let mut noise = Noise::new(seed);
    let decay = decay_per_sample();
    for (k, tap) in h.iter_mut().enumerate().skip(TAIL_START) {
        let age = age_of(k);
        *tap = 0.5 * gain * 10f32.powf(-12.0 / 20.0) * noise.uniform() * (-decay * age).exp();
    }
    h
}

/// The echo path: the reference in, the echo and the room noise out, sample by sample.
#[derive(Debug)]
pub(crate) struct EchoPath {
    h: Vec<f32>,
    hist: Vec<f32>,
    last_nonzero: Option<usize>,
    noise: PinkNoise,
}

impl EchoPath {
    /// The room at `gain_db` (0 is the design's gains; the measurement sweeps -6 to +6), with a seed for the tail and noise.
    #[must_use]
    pub(crate) fn new(gain_db: f64, seed: u64) -> Self {
        Self {
            h: response(gain_db, seed),
            hist: Vec::new(),
            last_nonzero: None,
            noise: PinkNoise::new(seed ^ 0x5eed),
        }
    }

    /// The microphone's echo and room noise for one frame of reference samples (the reference is what the sink played).
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the drift of 50 ppm, in whole samples"
    )]
    pub(crate) fn process(&mut self, reference: &[f32]) -> Vec<f32> {
        let mut out = Vec::with_capacity(reference.len());
        for &r in reference {
            self.hist.push(r);
            let n = self.hist.len() - 1;
            if r != 0.0 {
                self.last_nonzero = Some(n);
            }
            // The drift moves the echo by one more sample every 20000 samples (50 ppm).
            let idx = n.saturating_sub((n as f64 * DRIFT) as usize);
            let echo = match self.last_nonzero {
                Some(last) if idx >= FIRST && idx < last + LEN => self.convolve(idx),
                _ => 0.0,
            };
            out.push(echo + self.noise.next());
        }
        out
    }

    /// The response applied to the reference ending at `idx`.
    fn convolve(&self, idx: usize) -> f32 {
        let kmax = (LEN - 1).min(idx);
        self.h[FIRST..=kmax]
            .iter()
            .zip(self.hist[idx - kmax..=idx - FIRST].iter().rev())
            .map(|(h, x)| h * x)
            .sum()
    }
}

/// A xorshift generator: deterministic, no dependency.
#[derive(Debug)]
struct Noise(u64);

impl Noise {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    /// A uniform value in -1..1.
    #[expect(clippy::cast_precision_loss, reason = "a 53-bit integer scaled to -1..1 for a room")]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the 53-bit value is narrowed to the f32 sample"
    )]
    fn uniform(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) as f64 / (1u64 << 52) as f64 - 1.0) as f32
    }
}

/// Pink noise (Kellet's filter of white noise), scaled to the room's RMS.
#[derive(Debug)]
struct PinkNoise {
    white: Noise,
    b: [f32; 7],
    scale: f32,
}

impl PinkNoise {
    fn new(seed: u64) -> Self {
        let mut calibration = Self {
            white: Noise::new(seed),
            b: [0.0; 7],
            scale: 1.0,
        };
        let sum: f64 = (0..RATE).map(|_| f64::from(calibration.raw()).powi(2)).sum();
        let rms = rms_of(sum / f64::from(RATE));
        calibration.scale = ROOM_RMS / rms.max(1e-9);
        calibration.b = [0.0; 7];
        calibration
    }

    fn raw(&mut self) -> f32 {
        let w = self.white.uniform();
        let b = &mut self.b;
        b[0] = 0.99886 * b[0] + w * 0.055_517_9;
        b[1] = 0.99332 * b[1] + w * 0.075_075_9;
        b[2] = 0.96900 * b[2] + w * 0.153_852;
        b[3] = 0.86650 * b[3] + w * 0.310_485_6;
        b[4] = 0.55000 * b[4] + w * 0.532_952_2;
        b[5] = -0.7616 * b[5] - w * 0.016_898;
        let out = b[0] + b[1] + b[2] + b[3] + b[4] + b[5] + b[6] + w * 0.5362;
        b[6] = w * 0.115_926;
        out * 0.11
    }

    fn next(&mut self) -> f32 {
        self.raw() * self.scale
    }
}
