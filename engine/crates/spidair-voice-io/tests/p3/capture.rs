//! VM-10: the capture front end (16 kHz mono, 32 ms frames, noise suppression and high-pass on, no AGC).

use spidair_voice_io::capture::FrontEnd;

/// The RMS of a block (0 for an empty block).
fn rms(block: &[f32]) -> f32 {
    if block.is_empty() {
        return 0.0;
    }
    let sum: f32 = block.iter().map(|v| v * v).sum();
    #[expect(clippy::cast_precision_loss, reason = "a test block of a few seconds of samples")]
    let len = block.len() as f32;
    (sum / len).sqrt()
}

/// Uniform pseudo-random noise with the given RMS (a deterministic generator, no dependency).
fn noise(len: usize, rms_target: f32, seed: u64) -> Vec<f32> {
    let mut state = seed;
    // A uniform -1..1 source has an RMS of 1/sqrt(3).
    let amp = rms_target * 3f32.sqrt();
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            #[expect(
                clippy::cast_precision_loss,
                reason = "a 53-bit integer scaled to -1..1 for a test signal"
            )]
            let unit = (state >> 11) as f32 / (1u64 << 52) as f32 - 1.0;
            unit * amp
        })
        .collect()
}

/// Runs a signal through the front end in 512-sample frames and returns the output.
fn through(front: &mut FrontEnd, input: &[f32]) -> Vec<f32> {
    input.chunks(512).flat_map(|frame| front.process(frame)).collect()
}

#[test]
fn vm10_front_end_is_16k_mono_32ms_with_noise_suppression_and_high_pass_and_no_agc() {
    let settings = FrontEnd::new().settings();
    assert_eq!(settings.rate_hz, 16_000, "VM-10: 16 kHz");
    assert_eq!(settings.frame_ms, 32, "VM-10: 32 ms frames");
    assert!(settings.mono, "VM-10: mono");
    assert!(settings.noise_suppression, "VM-10: noise suppression on");
    assert!(settings.high_pass, "VM-10: high-pass on");
    assert!(!settings.agc, "VM-10: no automatic gain control before voice detection");
    // The settings are what the front end says of itself; the suppression is also measured, past its first second. The
    // high-pass alone keeps nearly all of a white noise, so a clear drop is the suppressor's.
    let input = noise(16_000 * 3, 0.005_62, 0x5eed);
    let output = through(&mut FrontEnd::new(), &input);
    assert!(
        rms(&output[16_000..]) < rms(&input[16_000..]) * 0.75,
        "VM-10: steady room noise is suppressed (in {}, out {})",
        rms(&input[16_000..]),
        rms(&output[16_000..])
    );
}

#[test]
fn vm10_room_noise_at_minus45_dbfs_is_not_raised_by_the_front_end() {
    // -45 dBFS is an RMS of about 0.0056: the quiet room of VM-10.
    let input = noise(16_000 * 3, 0.005_62, 0x5eed);
    let mut front = FrontEnd::new();
    let output = through(&mut front, &input);
    assert_eq!(output.len(), input.len(), "the front end keeps the frame length");
    assert!(
        rms(&output) <= rms(&input) * 1.01,
        "VM-10: the level after the front end must not be raised (in {}, out {})",
        rms(&input),
        rms(&output)
    );
}

#[test]
fn vm10_quiet_voice_is_not_gained_up_without_agc() {
    // A 150 Hz tone at -40 dBFS (an RMS of 0.01): with AGC off, the level after the front end is not raised.
    let input: Vec<f32> = (0..16_000 * 2)
        .map(|i| {
            #[expect(clippy::cast_precision_loss, reason = "a sample index of a test tone")]
            let t = i as f32 / 16_000.0;
            0.014_14 * (std::f32::consts::TAU * 150.0 * t).sin()
        })
        .collect();
    let mut front = FrontEnd::new();
    let output = through(&mut front, &input);
    assert!(
        rms(&output) <= rms(&input) * 1.01,
        "VM-10: no AGC, so a quiet voice is not raised (in {}, out {})",
        rms(&input),
        rms(&output)
    );
}
