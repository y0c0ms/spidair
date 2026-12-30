//! Silero VAD v5 (MIT; design 5.1, VM-11): the speech probability of each 32 ms frame, run in process on tract (pure Rust).
//! The model is `models/silero_vad.onnx` (sha256 in the change record), included in the binary. The state (LSTM h and c)
//! and the 64-sample context carry from frame to frame, as the reference implementation does at 16 kHz.

use std::sync::Arc;
use tract_onnx::prelude::*;

/// The model file, as shipped with the helper.
const MODEL: &[u8] = include_bytes!("../models/silero_vad.onnx");

thread_local! {
    /// How many times this thread loaded the model (VM-192: a test reads it; the helper never does).
    static LOADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The model loads made on the calling thread (VM-192: with voice off the count stays at zero).
#[cfg(test)]
pub(crate) fn loads_on_this_thread() -> usize {
    LOADS.with(std::cell::Cell::get)
}
/// Samples of the frame the model reads (32 ms at 16 kHz).
const CHUNK: usize = 512;
/// Samples of the previous frame the model reads before the chunk (64 at 16 kHz).
const CONTEXT: usize = 64;
/// The LSTM state: two tensors of 128 units (h and c), as the model's `state` input.
const STATE_LEN: usize = 2 * 128;
/// The probability at or above which a frame is voiced (the model's default threshold).
pub(crate) const THRESHOLD: f32 = 0.5;

/// The planned model: tract plans it behind an `Arc` (its `run` takes `&Arc<Self>`).
type Runnable = Arc<TypedRunnableModel>;

/// The voice detector: one per open session. The model is loaded once; each call is one frame in order.
pub(crate) struct Detector {
    model: Runnable,
    state: Vec<f32>,
    context: Vec<f32>,
}

impl std::fmt::Debug for Detector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Detector").finish_non_exhaustive()
    }
}

impl Detector {
    /// Loads the model.
    ///
    /// # Errors
    /// When the model does not load or does not plan for 16 kHz frames (the message names the step).
    pub(crate) fn new() -> Result<Self, String> {
        LOADS.with(|loads| loads.set(loads.get() + 1));
        let model: Runnable = onnx()
            .model_for_read(&mut std::io::Cursor::new(MODEL))
            .map_err(|e| format!("silero: read the model: {e}"))?
            .with_input_fact(0, f32::fact([1, CONTEXT + CHUNK]).into())
            .map_err(|e| format!("silero: input: {e}"))?
            .with_input_fact(1, f32::fact([2, 1, 128]).into())
            .map_err(|e| format!("silero: state: {e}"))?
            .with_input_fact(2, TypedFact::dt_shape(i64::datum_type(), [0usize; 0]).into())
            .map_err(|e| format!("silero: rate: {e}"))?
            .into_optimized()
            .map_err(|e| format!("silero: optimise: {e}"))?
            .into_runnable()
            .map_err(|e| format!("silero: plan: {e}"))?;
        Ok(Self {
            model,
            state: vec![0.0; STATE_LEN],
            context: vec![0.0; CONTEXT],
        })
    }

    /// Another detector of the same model, which has heard nothing.
    pub(crate) fn another(&self) -> Self {
        Self {
            model: Arc::clone(&self.model),
            state: vec![0.0; STATE_LEN],
            context: vec![0.0; CONTEXT],
        }
    }

    /// The speech probability of one frame of 512 samples in -1..1, after the frames before it.
    ///
    /// # Errors
    /// When the frame is not 512 samples or the model fails to run (the message names the step).
    pub(crate) fn probability(&mut self, frame: &[f32]) -> Result<f32, String> {
        if frame.len() != CHUNK {
            return Err(format!("silero: a frame is {CHUNK} samples, not {}", frame.len()));
        }
        let mut input = Vec::with_capacity(CONTEXT + CHUNK);
        input.extend_from_slice(&self.context);
        input.extend_from_slice(frame);
        let input = Tensor::from_shape(&[1, CONTEXT + CHUNK], &input).map_err(|e| format!("silero: input: {e}"))?;
        let state = Tensor::from_shape(&[2, 1, 128], &self.state).map_err(|e| format!("silero: state: {e}"))?;
        let rate = tensor0(16_000i64);
        let out = self
            .model
            .run(tvec!(input.into(), state.into(), rate.into()))
            .map_err(|e| format!("silero: run: {e}"))?;
        let prob = out
            .first()
            .and_then(floats)
            .and_then(|s| s.first().copied())
            .ok_or_else(|| "silero: the model gave no probability".to_owned())?;
        if let Some(next) = out.get(1).and_then(floats)
            && next.len() == STATE_LEN
        {
            self.state.copy_from_slice(&next);
        }
        self.context.copy_from_slice(&frame[CHUNK - CONTEXT..]);
        Ok(prob)
    }
}

/// The f32 values of an output tensor (a copy: the outputs are a few hundred numbers).
fn floats(value: &TValue) -> Option<Vec<f32>> {
    value
        .try_as_plain_ram()
        .ok()?
        .as_slice::<f32>()
        .ok()
        .map(<[f32]>::to_vec)
}

#[cfg(test)]
mod tests {
    use super::{CHUNK, Detector};

    /// Room noise at -45 dBFS (an RMS of 0.0056) as frames of 512 samples.
    fn room_noise(frames: usize) -> Vec<f32> {
        let mut state: u64 = 7;
        (0..frames * CHUNK)
            .map(|_| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                #[expect(clippy::cast_precision_loss, reason = "a 24-bit slice of the generator in -1..1")]
                let unit = ((state >> 40) as f32) / (1u32 << 23) as f32 - 1.0;
                unit * 0.0056 * 3f32.sqrt()
            })
            .collect()
    }

    fn probabilities(samples: &[f32]) -> Vec<f32> {
        let mut detector = Detector::new().unwrap_or_else(|e| panic!("{e}"));
        samples
            .as_chunks::<CHUNK>()
            .0
            .iter()
            .map(|frame| detector.probability(frame).unwrap_or_else(|e| panic!("{e}")))
            .collect()
    }

    /// The synthetic vowel train is speech to the detector; room noise is not (the model's own threshold, 0.5).
    #[test]
    fn silero_classifies_the_vowel_train_as_speech_and_room_noise_as_not() {
        let speech: Vec<f32> = crate::synth::vowel_train(1500, 3)
            .iter()
            .map(|s| f32::from(*s) / 32_768.0)
            .collect();
        let voiced = probabilities(&speech).iter().filter(|p| **p >= 0.5).count();
        assert!(
            voiced >= 30,
            "the vowel train must read as speech in most of its 46 frames (got {voiced})"
        );
        let noisy = probabilities(&room_noise(40)).iter().filter(|p| **p >= 0.5).count();
        assert_eq!(noisy, 0, "room noise at -45 dBFS must not read as speech");
    }
}
