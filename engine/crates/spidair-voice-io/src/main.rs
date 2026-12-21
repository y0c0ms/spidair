//! The helper binary. `--rig` allows the rig-only fields of `open`: `mic_file`, `sink`, `reference_map`,
//! `rig_suspend_sink` and `rig_pcm_dir`.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(spidair_voice_io::rig::run(&args));
}
