//! The helper binary: JSON lines on stdin and stdout (design 4.2). `open` starts the devices; the rig-only fields of
//! `open` (`mic_file`, `sink`, `reference_map`, `rig_suspend_sink`, `rig_pcm_dir`) run the same session on recorded input.

fn main() {
    // The binary also starts the helper's tools (see `child`).
    let code = spidair_voice_io::child::run_tool().unwrap_or_else(spidair_voice_io::rig::run);
    std::process::exit(code);
}
