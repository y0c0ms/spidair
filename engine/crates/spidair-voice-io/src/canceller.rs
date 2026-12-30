//! The echo canceller of the rig, behind one trait (design 5.3). The P2 implementation is a software normalised LMS
//! filter in process: the rig's echo is simulated in process, so the canceller sees the same reference the rig played.
//! The `PipeWire` echo-cancel module is not wired in P2 (see the change record); a second implementation of this trait
//! replaces this one when the module is.

/// Taps of the adaptive filter: 256 ms at 16 kHz, which covers the direct path, the early reflections and the tail of the
/// simulated room (the tail is 40 dB down by then).
const TAPS: usize = 4096;
/// Largest reference delay searched for at start (128 ms).
const LAG_MAX: usize = 2048;
/// Samples of the correlation that picks the delay (250 ms).
const WIN: usize = 4000;
/// Samples needed before the delay can be picked.
const EST_MIN: usize = WIN + LAG_MAX;
/// NLMS step size.
const MU: f32 = 0.5;
/// Regulariser of the normalised step.
const EPS: f32 = 1e-6;
/// How often the delay is checked again: 0.5 s. A clock drift of 50 ppm (design 19.2) moves the echo by one sample every
/// 1.25 s, so a delay picked once at start drifts out of the taps.
const RESYNC: usize = 8_000;
/// How far from the delay picked last a resync looks, in samples (the drift moves it by one sample at a time).
const RESYNC_SPAN: isize = 4;

/// A canceller: the residual of the microphone after the reference is taken out.
pub(crate) trait Canceller {
    /// Cancels the reference from one microphone frame; returns the residual, one sample per input sample. A silent
    /// reference leaves the microphone as it is.
    fn process(&mut self, mic: &[f32], reference: &[f32]) -> Vec<f32>;
}

/// The software canceller: a delay picked once from the first correlation, then an NLMS filter over the reference.
#[derive(Debug, Default)]
pub(crate) struct SoftNlms {
    taps: Vec<f32>,
    mic: Vec<f32>,
    refh: Vec<f32>,
    lag: Option<usize>,
    /// Samples since the delay was last checked (`RESYNC`).
    since_resync: usize,
}

impl SoftNlms {
    /// A fresh canceller (a fresh start: no delay picked, all taps zero).
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            taps: vec![0.0; TAPS],
            ..Self::default()
        }
    }

    /// Picks the delay: the lag in 0..=`LAG_MAX` whose correlation with the recent microphone is largest in size. Waits
    /// while the reference is silent.
    fn estimate(&mut self) {
        let len = self.mic.len();
        if self.lag.is_some() || len < EST_MIN {
            return;
        }
        let energy: f32 = self.refh[len - WIN..].iter().map(|v| v * v).sum();
        if energy < 1e-6 {
            return;
        }
        let mic = &self.mic[len - WIN..];
        let mut best = (0usize, 0.0f32);
        for lag in 0..=LAG_MAX {
            let reference = &self.refh[len - WIN - lag..len - lag];
            let corr: f32 = mic.iter().zip(reference).map(|(m, r)| m * r).sum();
            if corr.abs() > best.1 {
                best = (lag, corr.abs());
            }
        }
        self.lag = Some(best.0);
    }

    /// Drops all but the last `TAPS + LAG_MAX + WIN` samples of both buffers. The estimate reads the last `EST_MIN` of them,
    /// and a step reads back `TAPS` samples at the delay, so nothing older is read again (SHOULD 1).
    fn trim(&mut self) {
        let keep = TAPS + LAG_MAX + WIN;
        let excess = self.mic.len().saturating_sub(keep);
        self.mic.drain(..excess);
        let excess = self.refh.len().saturating_sub(keep);
        self.refh.drain(..excess);
    }

    /// Checks the delay again near the one picked: when a neighbour correlates best, the echo has drifted, so the delay moves
    /// by that many samples and the taps move with it (tap `k` at the new delay is tap `k + d` at the old one).
    fn resync(&mut self) {
        let (len, Some(lag)) = (self.mic.len(), self.lag) else {
            return;
        };
        if len < WIN + lag + RESYNC_SPAN.unsigned_abs() {
            return;
        }
        let mic = &self.mic[len - WIN..];
        let mut best = (0isize, 0.0f32);
        for d in -RESYNC_SPAN..=RESYNC_SPAN {
            let Ok(cand) = usize::try_from(isize::try_from(lag).unwrap_or(0) + d) else {
                continue;
            };
            if len < WIN + cand {
                continue;
            }
            let reference = &self.refh[len - WIN - cand..len - cand];
            let corr: f32 = mic.iter().zip(reference).map(|(m, r)| m * r).sum();
            if corr.abs() > best.1 {
                best = (d, corr.abs());
            }
        }
        let d = best.0;
        if d == 0 {
            return;
        }
        let moved = usize::try_from(isize::try_from(lag).unwrap_or(0) + d).unwrap_or(lag);
        self.lag = Some(moved);
        let k = d.unsigned_abs();
        if d > 0 {
            self.taps.rotate_left(k);
            self.taps[TAPS - k..].fill(0.0);
        } else {
            self.taps.rotate_right(k);
            self.taps[..k].fill(0.0);
        }
    }

    /// One sample: the prediction from the reference window at the picked delay, the error, and the tap update.
    fn step(&mut self, n: usize, lag: usize, m: f32) -> f32 {
        let Some(newest) = n.checked_sub(lag) else {
            return m;
        };
        // Delay k reads reference sample newest - k; `window` is the reference in time order, ending at `newest`.
        let lo = (newest + 1).saturating_sub(TAPS);
        let window = &self.refh[lo..=newest];
        let power: f32 = window.iter().map(|v| v * v).sum();
        if power < 1e-9 {
            return m;
        }
        let pred: f32 = window.iter().rev().zip(&self.taps).map(|(x, w)| x * w).sum();
        let err = m - pred;
        let gain = MU * err / (power + EPS);
        for (w, x) in self.taps.iter_mut().zip(window.iter().rev()) {
            *w += gain * x;
        }
        err
    }
}

impl Canceller for SoftNlms {
    fn process(&mut self, mic: &[f32], reference: &[f32]) -> Vec<f32> {
        self.mic.extend_from_slice(mic);
        self.refh.extend_from_slice(reference);
        self.estimate();
        self.since_resync += mic.len();
        if self.since_resync >= RESYNC {
            self.since_resync = 0;
            self.resync();
        }
        let out = match self.lag {
            None => mic.to_vec(),
            Some(lag) => {
                let start = self.mic.len() - mic.len();
                mic.iter()
                    .enumerate()
                    .map(|(i, &m)| self.step(start + i, lag, m))
                    .collect()
            }
        };
        self.trim();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{LAG_MAX, SoftNlms, TAPS, WIN};

    /// Samples of one capture frame (32 ms at 16 kHz).
    const FRAME_LEN: usize = 512;

    /// The most a buffer may hold: the samples a later step or estimate reads, and one frame.
    const BOUND: usize = TAPS + LAG_MAX + WIN + FRAME_LEN;

    /// SHOULD 1 (review): the mic and reference buffers grew by 512 samples a frame without limit (about 115 MB an hour).
    /// A 10-minute run keeps them bounded: the bulk is silent (no delay is picked, so only the trim runs), then the
    /// reference is active and the filter adapts (the steps read the tail of the buffers).
    #[test]
    #[expect(clippy::cast_precision_loss, reason = "the sine of a frame index: a small integer")]
    fn ten_minutes_keep_the_buffers_bounded() {
        let mut canceller = SoftNlms::new();
        let silent = vec![0.0f32; FRAME_LEN];
        for frame in 0..(10 * 60 * 16_000 / FRAME_LEN) {
            let _ = super::Canceller::process(&mut canceller, &silent, &silent);
            assert!(
                canceller.mic.len() <= BOUND && canceller.refh.len() <= BOUND,
                "frame {frame}: the buffers hold {} and {} samples, the bound is {BOUND}",
                canceller.mic.len(),
                canceller.refh.len()
            );
        }
        let tone: Vec<f32> = (0..FRAME_LEN).map(|i| (i as f32 * 0.3).sin() * 0.1).collect();
        for frame in 0..40 {
            let _ = super::Canceller::process(&mut canceller, &tone, &tone);
            assert!(
                canceller.mic.len() <= BOUND && canceller.refh.len() <= BOUND,
                "adapting frame {frame}: the buffers hold {} and {} samples, the bound is {BOUND}",
                canceller.mic.len(),
                canceller.refh.len()
            );
        }
        assert!(
            canceller.lag.is_some(),
            "the delay was picked, so the filter adapted over the tail"
        );
    }
}
