//! Platform specifics of a hook process. On unix it runs `sh -c` in its own process group, so a timeout ends the whole
//! tree. On Windows it runs under Git Bash when that is installed (as Node's harness does), else under `cmd /C`; a
//! timeout kills the tree with a Job Object.

use std::process::{Child, Command};

use spidair_proctree::ProcessTree;

/// The command that runs a hook command line: `sh -c` on unix.
#[cfg(unix)]
pub(crate) fn shell(command: &str) -> Command {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(command);
    cmd
}

/// The command that runs a hook command line on Windows: Git Bash (`bash -c`) when installed, else `cmd /d /s /c`.
/// The WSL launcher `System32\bash.exe` is never used: it runs commands in a Linux distribution, not on this machine.
#[cfg(windows)]
pub(crate) fn shell(command: &str) -> Command {
    use std::os::windows::process::CommandExt;
    if let Some(bash) = git_bash() {
        let mut cmd = Command::new(bash);
        cmd.arg("-c")
            .arg(format!("{}\n{command}", spidair_proctree::utf8_console()));
        return cmd;
    }
    let mut cmd = Command::new("cmd");
    // Raw, as Node does for `shell: true`: cmd's quote rules differ from the C runtime's, and /s strips the outer quotes.
    cmd.raw_arg(format!(
        "/d /s /c \"{} & {command}\"",
        spidair_proctree::utf8_console_cmd()
    ));
    cmd
}

/// The bytes written to the command's stdin for `input` (the hook's JSON payload). On the `cmd /C` path one trailing
/// `\n` is added: cmd readers (`more`, `findstr`, `set /p`, batch files) drop an unterminated last line, so a hook that
/// reads its stdin would get nothing. `sh` and Git Bash read the payload as written, so they get it unchanged.
#[cfg(unix)]
pub(crate) fn stdin_bytes(input: &[u8]) -> Vec<u8> {
    input.to_vec()
}

/// See the unix version; here the newline is added only when the `cmd /C` path is in use (no Git Bash).
#[cfg(windows)]
pub(crate) fn stdin_bytes(input: &[u8]) -> Vec<u8> {
    let mut bytes = input.to_vec();
    if git_bash().is_none() {
        bytes.push(b'\n');
    }
    bytes
}

/// Git for Windows' `bash.exe` in its default install directories, if it is there.
#[cfg(windows)]
pub(crate) fn git_bash() -> Option<std::path::PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|dir| std::path::PathBuf::from(dir).join("Git").join("bin").join("bash.exe"))
        .find(|path| path.is_file())
}

/// Puts the command in its own process group.
#[cfg(unix)]
pub(crate) fn own_group(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

/// Gives the command a console of its own, without a window: [`shell`] sets that console to UTF-8, and the user's terminal
/// stays as it is.
#[cfg(windows)]
pub(crate) fn own_group(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// Puts the command in its own process group (unix); elsewhere the child is killed alone.
#[cfg(not(any(unix, windows)))]
pub(crate) fn own_group(_cmd: &mut Command) {}

/// Kills the process group led by `child` (unix), then the child. Errors are ignored: the process may have exited.
#[cfg(unix)]
pub(crate) fn kill_tree(child: &mut Child, _tree: &ProcessTree) {
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;
    if let Ok(pid) = i32::try_from(child.id()) {
        let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
    }
    let _ = child.kill();
}

/// Kills the child and its descendants (Windows). The tree is killed first because it can still reach the child's
/// descendants after the child has exited, which `taskkill /T` alone cannot.
#[cfg(windows)]
pub(crate) fn kill_tree(child: &mut Child, tree: &ProcessTree) {
    tree.kill();
    let _ = child.kill();
}

/// Kills the child (other platforms have no process groups).
#[cfg(not(any(unix, windows)))]
pub(crate) fn kill_tree(child: &mut Child, _tree: &ProcessTree) {
    let _ = child.kill();
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn stdin_is_the_payload_unchanged_under_sh() {
        assert_eq!(super::stdin_bytes(b"{\"a\":1}"), b"{\"a\":1}");
    }
}
