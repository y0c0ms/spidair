//! Synthetic speech (the check clip of VM-21, and the rig's speech fixtures): a formant-based vowel train. A glottal
//! harmonic series with a little pitch jitter is shaped by three formant resonances per vowel, and a syllable envelope
//! at 3.5 Hz makes the dips between syllables. It is a stand-in for a voice, not a recording: nothing here is a person.

/// The capture rate (16 kHz mono).
const RATE: f64 = 16_000.0;
/// The highest harmonic kept (Hz): the band where the formants of a voice sit.
const TOP_HZ: f64 = 4_000.0;
/// Formant frequencies and bandwidths (Hz) of five vowels, in turn: a, i, u, e, o.
const VOWELS: [[(f64, f64); 3]; 5] = [
    [(700.0, 90.0), (1220.0, 110.0), (2600.0, 160.0)],
    [(300.0, 70.0), (2300.0, 120.0), (3000.0, 170.0)],
    [(350.0, 70.0), (800.0, 90.0), (2500.0, 160.0)],
    [(530.0, 80.0), (1840.0, 120.0), (2480.0, 160.0)],
    [(450.0, 80.0), (1000.0, 100.0), (2600.0, 160.0)],
];
/// Syllables per second (the amplitude envelope).
const SYLLABLE_HZ: f64 = 3.5;

/// The spectral envelope of a vowel at harmonic frequency `freq`: three resonances, each a Lorentzian peak.
fn envelope(vowel: &[(f64, f64); 3], freq: f64) -> f64 {
    vowel
        .iter()
        .map(|(centre, width)| 1.0 / (1.0 + ((freq - centre) / width).powi(2)))
        .sum()
}

/// Harmonics the generator keeps at most (the band to `TOP_HZ` at the lowest pitch is 34).
const MAX_HARMONICS: usize = 40;
/// Samples each vowel lasts (180 ms at 16 kHz).
const VOWEL_SAMPLES: usize = 2_880;

/// Converts a sample in -1..1 to 16 bits.
#[expect(
    clippy::cast_possible_truncation,
    reason = "clamped to the 16-bit range before the rounding and the cast"
)]
fn to_i16(value: f64) -> i16 {
    (value.clamp(-1.0, 1.0) * f64::from(i16::MAX)).round() as i16
}

/// A vowel train of `ms` milliseconds at 16 kHz, in 16-bit samples. `seed` changes the pitch jitter. Peak level is about
/// -10 dBFS.
#[must_use]
pub fn vowel_train(ms: u32, seed: u64) -> Vec<i16> {
    let len = usize::try_from(u64::from(ms) * 16_000 / 1000).unwrap_or(0);
    let mut rng = seed | 1;
    let mut jitter = move || {
        rng = rng
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        #[expect(
            clippy::cast_precision_loss,
            reason = "a 24-bit slice of the generator scaled to -1..1"
        )]
        let unit = ((rng >> 40) as f64) / f64::from(1u32 << 23) - 1.0;
        unit * 0.02
    };
    let mut phases = [0.0f64; MAX_HARMONICS];
    let mut out = Vec::with_capacity(len);
    let mut f0_drift = 0.0;
    for n in 0..len {
        let t = f64::from(u32::try_from(n).unwrap_or(u32::MAX)) / RATE;
        if n % 512 == 0 {
            f0_drift += jitter();
        }
        let f0 = 118.0 * (1.0 + 0.08 * (std::f64::consts::TAU * 0.4 * t).sin() + f0_drift.clamp(-0.1, 0.1));
        let vowel = &VOWELS[(n / VOWEL_SAMPLES) % VOWELS.len()];
        let mut sample = 0.0;
        let mut norm = 0.0;
        for (index, phase) in phases.iter_mut().enumerate() {
            let harmonic = f64::from(u32::try_from(index + 1).unwrap_or(0));
            let freq = f0 * harmonic;
            if freq > TOP_HZ {
                break;
            }
            let amp = envelope(vowel, freq) / harmonic;
            *phase += std::f64::consts::TAU * freq / RATE;
            sample += amp * phase.sin();
            norm += amp;
        }
        let syllable = 0.5 - 0.5 * (std::f64::consts::TAU * SYLLABLE_HZ * t).cos();
        let env = 0.15 + 0.85 * syllable;
        let value = if norm > 0.0 { sample / norm * env * 0.3 } else { 0.0 };
        out.push(to_i16(value));
    }
    out
}
