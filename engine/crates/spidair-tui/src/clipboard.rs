//! The system clipboard, as Pi's `copyToClipboard` does it: a platform clipboard command first (`pbcopy`, `clip`,
//! `wl-copy`, `xclip`, `xsel`, `termux-clipboard-set`), then the terminal's OSC 52 sequence. OSC 52 is the route over
//! ssh, in multiplexers, and on a headless machine, where no command can reach the clipboard the user sees.

use std::io::{self, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// The largest OSC 52 payload (base64 characters) a terminal is asked for; Pi's limit.
const MAX_OSC52_ENCODED: usize = 100_000;
/// How long a clipboard command may run before it is killed.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

/// The OSC 52 sequence that puts `text` on the terminal's clipboard; `None` when the payload is over the size limit.
pub fn osc52_sequence(text: &str) -> Option<String> {
    let encoded = STANDARD.encode(text);
    (encoded.len() <= MAX_OSC52_ENCODED).then(|| format!("\x1b]52;c;{encoded}\x07"))
}

/// Writes the OSC 52 sequence for `text` to the terminal.
///
/// # Errors
/// The text is over the size limit, or writing to the terminal failed.
pub fn copy_osc52(text: &str) -> io::Result<()> {
    let sequence = osc52_sequence(text).ok_or_else(|| io::Error::other("text exceeds the OSC 52 size limit"))?;
    let mut out = io::stdout().lock();
    out.write_all(sequence.as_bytes())?;
    out.flush()
}

/// The platform clipboard commands of this session, in Pi's order: the first one that succeeds wins.
fn clipboard_commands(env: impl Fn(&str) -> bool) -> Vec<(&'static str, &'static [&'static str])> {
    if cfg!(target_os = "macos") {
        return vec![("pbcopy", &[])];
    }
    if cfg!(windows) {
        return vec![("clip", &[])];
    }
    let mut commands = Vec::new();
    if env("TERMUX_VERSION") {
        commands.push(("termux-clipboard-set", &[][..]));
    }
    if env("WAYLAND_DISPLAY") {
        commands.push(("wl-copy", &["-t", "text/plain"][..]));
    }
    if env("DISPLAY") {
        commands.push(("xclip", &["-selection", "clipboard"][..]));
        commands.push(("xsel", &["--clipboard", "--input"][..]));
    }
    commands
}

/// Runs `program` with `text` on its stdin; true when it exited successfully within [`COMMAND_TIMEOUT`].
pub(crate) fn run_command(program: &str, args: &[&str], text: &str) -> bool {
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        // On a thread of its own: a tool that does not read would hold the write of a long text for ever, and the time
        // limit below would never start. A tool that exits before reading its input is a failed copy, not an error.
        let text = text.to_owned();
        thread::spawn(move || stdin.write_all(text.as_bytes()).ok());
    }
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if started.elapsed() < COMMAND_TIMEOUT => thread::sleep(Duration::from_millis(10)),
            _ => {
                child.kill().ok();
                child.wait().ok();
                return false;
            }
        }
    }
}

/// Pi's decision, with the effects passed in: `run` runs a clipboard command, `osc52` writes a sequence. Returns the
/// error to show when the text reached no clipboard.
///
/// # Errors
/// The clipboard is unavailable here; the message says why and what to install.
fn copy_with(
    text: &str,
    env: impl Fn(&str) -> bool,
    run: impl Fn(&str, &[&str], &str) -> bool,
    osc52: impl FnOnce(&str) -> bool,
) -> io::Result<()> {
    let commands = clipboard_commands(&env);
    let mut copied = commands.iter().any(|(program, args)| run(program, args, text));
    // A remote session also emits OSC 52, so the copy reaches the client's clipboard; a headless one has no other.
    let remote = env("SSH_CONNECTION") || env("SSH_CLIENT") || env("MOSH_CONNECTION") || env("PI_CLIPBOARD_OSC52");
    let headless = cfg!(target_os = "linux") && !env("DISPLAY") && !env("WAYLAND_DISPLAY") && !env("TERMUX_VERSION");
    let mut oversized = false;
    if remote || (!copied && headless) {
        if osc52(text) {
            copied = true;
        } else {
            oversized = true;
        }
    }
    if copied {
        return Ok(());
    }
    let message = if oversized {
        "Clipboard unavailable: text exceeds the OSC 52 size limit"
    } else if env("TERMUX_VERSION") {
        "Clipboard unavailable: install the Termux:API app and `termux-api` package"
    } else if env("WAYLAND_DISPLAY") {
        "Clipboard unavailable: install `wl-clipboard` (`wl-copy`) or check Wayland access"
    } else if env("DISPLAY") {
        "Clipboard unavailable: install `xclip` or `xsel`, or check X11 access"
    } else {
        "Clipboard unavailable"
    };
    Err(io::Error::other(message))
}

/// Puts `text` on the system clipboard: a platform command, else OSC 52 (see [`copy_with`]).
///
/// # Errors
/// The clipboard is unavailable (see [`copy_with`]), or the terminal could not be written.
pub fn copy(text: &str) -> io::Result<()> {
    let env = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    let mut write_error = None;
    let result = copy_with(text, env, run_command, |t| match copy_osc52(t) {
        Ok(()) => true,
        Err(e) => {
            write_error = Some(e);
            false
        }
    });
    match (result, write_error) {
        (Err(_), Some(e)) => Err(e),
        (result, _) => result,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashSet;

    use super::*;

    /// An environment with exactly these variables set.
    fn env(vars: &[&str]) -> impl Fn(&str) -> bool {
        let set: HashSet<String> = vars.iter().map(|v| (*v).to_owned()).collect();
        move |name| set.contains(name)
    }

    #[test]
    fn osc52_is_the_base64_payload_between_the_sequence_and_bel() {
        assert_eq!(osc52_sequence("hi").as_deref(), Some("\x1b]52;c;aGk=\x07"));
        // Non-ASCII text is encoded as UTF-8 bytes.
        assert_eq!(osc52_sequence("é").as_deref(), Some("\x1b]52;c;w6k=\x07"));
    }

    #[test]
    fn osc52_refuses_a_payload_over_the_limit() {
        // 75 000 bytes encode to exactly 100 000 base64 characters, which is still allowed.
        let fits = "a".repeat(75_000);
        assert!(osc52_sequence(&fits).is_some());
        assert!(osc52_sequence(&format!("{fits}a")).is_none());
    }

    /// The programs this platform tries on a desktop with a display, in order (`xclip`, `xsel` on Linux; `clip` on
    /// Windows; `pbcopy` on macOS). The expectations below follow them, so the tests hold on every OS.
    fn desktop_programs() -> Vec<&'static str> {
        clipboard_commands(env(&["DISPLAY"])).iter().map(|(p, _)| *p).collect()
    }

    #[test]
    fn a_working_command_copies_without_osc52() {
        let (first, first_args) = clipboard_commands(env(&["DISPLAY"]))[0];
        let written = RefCell::new(Vec::new());
        let result = copy_with(
            "text",
            env(&["DISPLAY"]),
            |program, args, text| {
                written
                    .borrow_mut()
                    .push((program.to_owned(), args.len(), text.to_owned()));
                true
            },
            |_| panic!("OSC 52 is only the fallback here"),
        );
        assert!(result.is_ok());
        assert_eq!(
            written.borrow().as_slice(),
            [(first.to_owned(), first_args.len(), "text".to_owned())]
        );
    }

    #[test]
    fn a_failed_command_falls_back_to_the_next_then_to_nothing_on_a_desktop() {
        let tried = RefCell::new(Vec::new());
        let result = copy_with(
            "t",
            env(&["DISPLAY"]),
            |program, _, _| {
                tried.borrow_mut().push(program.to_owned());
                false
            },
            |_| panic!("a desktop with a display does not use OSC 52 without a remote session"),
        );
        assert!(result.is_err());
        let expected = desktop_programs();
        assert_ne!(expected.len(), 0);
        assert_eq!(tried.borrow().as_slice(), expected);
        let message = result.unwrap_err().to_string();
        assert!(
            message.contains("xclip"),
            "the error names the tools to install: {message}"
        );
    }

    #[test]
    fn a_headless_machine_falls_back_to_osc52() {
        let sent = RefCell::new(Vec::new());
        let result = copy_with(
            "hello",
            env(&[]),
            |_, _, _| false,
            |t| {
                sent.borrow_mut().push(t.to_owned());
                true
            },
        );
        if cfg!(target_os = "linux") {
            assert!(result.is_ok());
            assert_eq!(sent.borrow().as_slice(), ["hello"]);
        } else {
            // Off Linux, OSC 52 is not the fallback of a headless machine: the copy fails with a plain message.
            assert!(result.is_err());
        }
    }

    #[test]
    fn a_remote_session_also_emits_osc52_after_a_working_command() {
        let sent = RefCell::new(0);
        let result = copy_with(
            "x",
            env(&["SSH_CONNECTION", "DISPLAY"]),
            |_, _, _| true,
            |_| {
                *sent.borrow_mut() += 1;
                true
            },
        );
        assert!(result.is_ok());
        assert_eq!(*sent.borrow(), 1);
    }

    #[test]
    fn an_oversized_text_reports_the_osc52_limit() {
        let big = "a".repeat(80_000);
        let result = copy_with(
            &big,
            env(&["SSH_CLIENT"]),
            |_, _, _| false,
            |t| osc52_sequence(t).is_some(),
        );
        let message = result.unwrap_err().to_string();
        assert!(message.contains("OSC 52 size limit"), "{message}");
    }

    #[test]
    fn the_commands_follow_pi_per_platform() {
        let cmds = clipboard_commands(env(&["WAYLAND_DISPLAY", "DISPLAY", "TERMUX_VERSION"]));
        if cfg!(target_os = "linux") {
            let names: Vec<&str> = cmds.iter().map(|(p, _)| *p).collect();
            assert_eq!(names, ["termux-clipboard-set", "wl-copy", "xclip", "xsel"]);
        }
    }

    #[test]
    fn a_missing_program_is_a_failed_command() {
        assert!(!run_command("spidair-no-such-clipboard-tool", &[], "x"));
    }

    #[cfg(unix)]
    #[test]
    fn a_command_gets_the_text_on_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.txt");
        let script = format!("cat > {}", out.display());
        assert!(run_command("sh", &["-c", &script], "piped text"));
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "piped text");
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_exits_nonzero_failed() {
        assert!(!run_command("sh", &["-c", "exit 3"], "x"));
    }

    /// A clipboard program that never reads holds no one: it is killed when its time is up, however long the text is.
    #[cfg(unix)]
    #[test]
    fn a_program_that_does_not_read_is_killed_in_time() {
        let begun = Instant::now();
        assert!(!run_command("sh", &["-c", "exec sleep 30"], &"x".repeat(1 << 20)));
        assert!(begun.elapsed() < Duration::from_secs(20), "{:?}", begun.elapsed());
    }
}
