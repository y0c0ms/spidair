//! The WAV input of the rig: the header check of a mic clip (read by the mic thread). Mono 16-bit PCM only. The helper
//! writes no audio file: the rig keeps what reached its null sink in memory (audio is never written to disk, V22).

use std::io::Read;

/// Reads the RIFF header of a mono 16-bit PCM WAV at `rate` and leaves the reader at the first data byte.
///
/// # Errors
/// When the stream is not such a WAV (the message names the requirement, not the content).
pub(crate) fn read_header(input: &mut impl Read, rate: u32) -> Result<(), String> {
    let mut head = [0u8; 12];
    input
        .read_exact(&mut head)
        .map_err(|_| "mic_file: too short for a WAV header".to_owned())?;
    if &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return Err("mic_file: not a RIFF/WAVE file".into());
    }
    loop {
        let mut chunk = [0u8; 8];
        input
            .read_exact(&mut chunk)
            .map_err(|_| "mic_file: no data chunk".to_owned())?;
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        if &chunk[0..4] == b"data" {
            return Ok(());
        }
        if &chunk[0..4] == b"fmt " {
            // The PCM fields read below end at byte 16: a shorter chunk is not a WAV we can read (review finding 1).
            if size < 16 {
                return Err("mic_file: fmt chunk shorter than 16 bytes".into());
            }
            let mut fmt = vec![0u8; usize::try_from(size.min(64)).unwrap_or(16)];
            input
                .read_exact(&mut fmt)
                .map_err(|_| "mic_file: short fmt chunk".to_owned())?;
            let format = u16::from_le_bytes([fmt[0], fmt[1]]);
            let channels = u16::from_le_bytes([fmt[2], fmt[3]]);
            let got_rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
            let bits = u16::from_le_bytes([fmt[14], fmt[15]]);
            if format != 1 || channels != 1 || got_rate != rate || bits != 16 {
                return Err(format!("mic_file: need {rate} Hz mono 16-bit PCM"));
            }
            skip_rest(input, size.saturating_sub(64))?;
        } else {
            skip_rest(input, size)?;
        }
        if size % 2 == 1 {
            skip_rest(input, 1)?;
        }
    }
}

fn skip_rest(input: &mut impl Read, mut n: u64) -> Result<(), String> {
    let mut buf = [0u8; 256];
    while n > 0 {
        let take = usize::try_from(n).unwrap_or(usize::MAX).min(buf.len());
        input
            .read_exact(&mut buf[..take])
            .map_err(|_| "mic_file: truncated chunk".to_owned())?;
        n -= take as u64;
    }
    Ok(())
}
