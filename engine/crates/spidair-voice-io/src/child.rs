//! The tools the helper starts (`pactl`, `parec`, `paplay`) end with the helper, however it ends. A kill or a signal
//! runs no code of the helper, and a tool that neither reads nor writes notices no closed pipe: `pactl subscribe` on a
//! quiet machine stayed for hours (24 Dec 2026).
//!
//! On Linux each tool is started by the helper's own binary ([`run_tool`]): it asks the kernel to kill it when its
//! parent ends (`PR_SET_PDEATHSIG`), closes every file it got but its three standard streams, and becomes the tool.
//! The kernel counts the parent as the *thread* that started the process: tools are started by the main loop only.
//! Elsewhere the tool is started as it is.

use std::process::Command;

/// The first argument that makes the helper's binary the start of a tool.
#[cfg(target_os = "linux")]
const FLAG: &str = "--tool-of";

/// Unit tests reach no sound server: they run in the test's own binary, on the machine of whoever runs them.
#[cfg(test)]
pub(crate) fn command(_tool: &str) -> std::io::Result<Command> {
    Err(std::io::Error::other("no tool is started by a unit test"))
}

/// The command that starts `tool` (found in `PATH`); its arguments are added by the caller.
///
/// # Errors
/// On Linux, when `PATH` has no program of that name.
#[cfg(not(test))]
#[cfg_attr(
    not(target_os = "linux"),
    expect(
        clippy::unnecessary_wraps,
        reason = "the signature it has on Linux, where the tool is looked up"
    )
)]
pub(crate) fn command(tool: &str) -> std::io::Result<Command> {
    #[cfg(target_os = "linux")]
    let command = through_the_helper(tool)?;
    #[cfg(not(target_os = "linux"))]
    let command = Command::new(tool);
    Ok(command)
}

/// The helper's own binary, asked to become `tool`.
#[cfg(all(target_os = "linux", not(test)))]
fn through_the_helper(tool: &str) -> std::io::Result<Command> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    // Looked up here: a missing tool is an error of the start, not a tool that stopped.
    let program = std::env::split_paths(&path)
        .map(|folder| folder.join(tool))
        .find(|file| {
            file.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .ok_or_else(|| std::io::Error::from(nix::errno::Errno::ENOENT))?;
    // The running binary, also after an update replaced its file.
    let mut command = Command::new("/proc/self/exe");
    command.arg(FLAG).arg(std::process::id().to_string()).arg(program);
    Ok(command)
}

/// When the binary was started to run a tool (see the module): becomes that tool, and returns an exit code only when
/// that fails. `None` for the helper itself.
#[must_use]
pub fn run_tool() -> Option<i32> {
    #[cfg(target_os = "linux")]
    {
        let mut args = std::env::args_os().skip(1);
        if args.next()? == FLAG {
            return Some(become_tool(args));
        }
    }
    None
}

/// The arguments are the helper's process id, the program and its arguments.
#[cfg(target_os = "linux")]
fn become_tool(mut args: impl Iterator<Item = std::ffi::OsString>) -> i32 {
    use nix::sys::signal::Signal;
    use std::os::unix::process::CommandExt;
    /// As a shell reports a program it cannot run.
    const CANNOT_RUN: i32 = 127;
    let helper = args.next().and_then(|a| a.to_str()?.parse::<i32>().ok());
    let Some(program) = args.next() else { return CANNOT_RUN };
    // First the signal, then the check: a helper that ended before the signal was set is the parent no more.
    if nix::sys::prctl::set_pdeathsig(Signal::SIGKILL).is_err() || Some(nix::unistd::getppid().as_raw()) != helper {
        return CANNOT_RUN;
    }
    close_inherited();
    let mut command = Command::new(&program);
    if let Some(name) = std::path::Path::new(&program).file_name() {
        command.arg0(name);
    }
    // Returns only when the program cannot be run.
    let _ = command.args(args).exec();
    CANNOT_RUN
}

/// Closes every open file but the standard streams: the helper may have got one from whoever started it (a lock of a
/// build slot stayed held by a tool).
#[cfg(target_os = "linux")]
fn close_inherited() {
    let open: Vec<i32> = std::fs::read_dir("/proc/self/fd")
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|fd| *fd > 2)
        .collect();
    for fd in open {
        // The folder's own is closed already: that one fails.
        let _ = nix::unistd::close(fd);
    }
}

#[cfg(test)]
mod tests {
    /// A unit test that opened a live session loaded an echo canceller on the machine's sound server and left
    /// `pactl subscribe` behind.
    #[test]
    fn a_unit_test_starts_no_tool() {
        assert!(super::command("pactl").is_err());
        assert!(crate::route::snapshot().is_none());
        assert!(crate::live::watch(std::sync::mpsc::channel().0).is_none());
    }
}
