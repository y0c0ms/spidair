//! The mic clock of the rig (VM-170): a WAV read in real time, one 512-sample frame every 32 ms, sent to the main loop.
//! When the clip ends, silence is sent (the room stays quiet). A FIFO or a clip that stops delivering stalls the loop's
//! watchdog instead: no frame is invented.

use super::Msg;
use crate::dsp::{FRAME, RATE};
use crate::wav;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// Starts the clock on `path`; frames go to `tx` until the receiver is gone.
pub(crate) fn spawn(path: PathBuf, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        if let Err(detail) = run(&path, &tx) {
            let _ = tx.send(Msg::MicFault(detail));
        }
    });
}

fn run(path: &Path, tx: &Sender<Msg>) -> Result<(), String> {
    let mut file = File::open(path).map_err(|_| "mic_file: cannot open the clip".to_owned())?;
    wav::read_header(&mut file, RATE)?;
    let start = Instant::now();
    let mut ended = false;
    let mut frame_no: u32 = 0;
    loop {
        let samples = if ended {
            vec![0; FRAME]
        } else {
            let (samples, full) = read_frame(&mut file)?;
            ended = !full;
            samples
        };
        if tx.send(Msg::Frame(samples)).is_err() {
            return Ok(());
        }
        frame_no += 1;
        let due = start + Duration::from_millis(32) * frame_no;
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
    }
}

/// Reads one frame of samples. The flag is false when the clip ended inside it (the frame is padded with silence).
fn read_frame(file: &mut File) -> Result<(Vec<i16>, bool), String> {
    let mut bytes = vec![0u8; FRAME * 2];
    let mut got = 0;
    while got < bytes.len() {
        match file.read(&mut bytes[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Err("mic_file: read failed".into()),
        }
    }
    let mut samples: Vec<i16> = bytes[..got - got % 2]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c))
        .collect();
    samples.resize(FRAME, 0);
    Ok((samples, got == bytes.len()))
}
