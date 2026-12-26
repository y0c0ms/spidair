//! Platform differences of the config module: home dir and the shell that runs `!command` keys.

use std::path::PathBuf;
use std::process::Command;

use super::Env;

/// The home-relative prefix Pi also accepts besides `~/` (Windows: `~\`).
#[cfg(windows)]
pub(super) const TILDE_SEP: &str = "~\\";
#[cfg(not(windows))]
pub(super) const TILDE_SEP: &str = "~/";

/// The user's home dir.
pub(super) fn home(env: &Env) -> Option<PathBuf> {
    #[cfg(windows)]
    let home = env.get("USERPROFILE").or_else(|| env.get("HOME"));
    #[cfg(not(windows))]
    let home = env.get("HOME");
    home.map(PathBuf::from)
}

/// A shell running `command` (Pi: `execSync`, i.e. `/bin/sh -c` or `cmd /C`).
pub(super) fn shell(command: &str) -> Command {
    #[cfg(windows)]
    let (shell, flag) = ("cmd", "/C");
    #[cfg(not(windows))]
    let (shell, flag) = ("/bin/sh", "-c");
    let mut cmd = Command::new(shell);
    cmd.arg(flag).arg(command);
    cmd
}
