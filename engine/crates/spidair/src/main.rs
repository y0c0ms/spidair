//! The `spidair` binary. The CLI is in the library: `spidair::run_cli_with`.

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    malloc_tuning::reexec();
    spidair::run_cli_with(Vec::new(), Vec::new())
}

/// glibc malloc keeps freed memory resident: a resumed 71 MB session held ~600 MB, of which ~350 MB was freed copies of
/// its images and messages (2026-12-03). Two glibc settings return it (steady 600 -> 230-270 MB, idle unchanged at
/// ~45 MB, same CPU): at most two arenas, and large blocks from mmap, freed straight back to the system. glibc reads
/// them from the environment at process start, and the workspace forbids the unsafe `mallopt`, so the binary starts
/// itself again once with them set. A value the user set is kept; `SPIDAIR_MALLOC_TUNED` (set on the second start)
/// stops a loop and opts out; a failed exec just runs on untuned.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod malloc_tuning {
    use std::os::unix::process::CommandExt;

    const DONE: &str = "SPIDAIR_MALLOC_TUNED";
    const SETTINGS: [(&str, &str); 2] = [("MALLOC_ARENA_MAX", "2"), ("MALLOC_MMAP_THRESHOLD_", "65536")];

    pub(super) fn reexec() {
        let missing: Vec<(&str, &str)> = SETTINGS
            .into_iter()
            .filter(|(key, _)| std::env::var_os(key).is_none())
            .collect();
        if missing.is_empty() || std::env::var_os(DONE).is_some() {
            return;
        }
        let Ok(exe) = spidair_types::self_exe() else {
            return;
        };
        let mut args = std::env::args_os();
        let mut command = std::process::Command::new(exe);
        if let Some(arg0) = args.next() {
            command.arg0(arg0);
        }
        command.args(args).env(DONE, "1").envs(missing);
        // Returns only when the exec failed: go on in this process, untuned.
        let _failed = command.exec();
    }
}
