//! The `spidair` binary. The CLI is in the library: `spidair::run_cli_with`.

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    spidair::malloc_tuning::reexec();
    spidair::run_cli_with(Vec::new(), Vec::new())
}
