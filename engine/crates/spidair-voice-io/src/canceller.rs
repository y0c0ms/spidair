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
        let Some(lag) = self.lag else {
            return mic.to_vec();
        };
        let start = self.mic.len() - mic.len();
        mic.iter()
            .enumerate()
            .map(|(i, &m)| self.step(start + i, lag, m))
            .collect()
    }
}
