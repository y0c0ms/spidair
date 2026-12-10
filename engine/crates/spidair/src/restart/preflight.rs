//! The restart's preflight: the candidate binary is resolved, then run as a child with [`PREFLIGHT_FLAG`] and must
//! answer its version line before the hand-over starts (see the module's parent for the whole sequence).

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use spidair_types::Result;

use super::{PREFLIGHT_FLAG, Stamp, original_exe, version_line};
use crate::args::Args;

/// How often the preflight child is polled while it runs.
const POLL: Duration = Duration::from_millis(20);
/// Lines of the candidate's stderr the refusal quotes.
const TAIL_LINES: usize = 20;
/// Characters of the candidate's output the refusal quotes.
const TAIL_CHARS: usize = 4000;

/// Resolves the candidate (the argument, else [`default_candidate`]) and says whether it is the running build.
pub(super) fn candidate(path: Option<&str>) -> std::result::Result<(PathBuf, bool), String> {
    let (original, stamp) = original_exe()?;
    let given = path.map(PathBuf::from);
    let named: PathBuf = given.unwrap_or_else(|| default_candidate(original));
    let candidate = std::fs::canonicalize(&named).map_err(|e| format!("restart refused: {}: {e}", named.display()))?;
    let meta = std::fs::metadata(&candidate).map_err(|e| format!("restart refused: {}: {e}", candidate.display()))?;
    if !meta.is_file() {
        return Err(format!("restart refused: {} is not a file", candidate.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(format!("restart refused: {} is not executable", candidate.display()));
        }
    }
    let same = candidate == original && Stamp::of(&meta) == stamp;
    Ok((candidate, same))
}

/// The binary a restart with no path runs: for a release install (the startup binary lives under
/// `~/.local/lib/spidair`), the one the `current` link points at, so `/update` (or `install.sh`) followed by `/restart`
/// runs the version just installed; for any other build (a checkout's `target/release`), the startup binary itself.
fn default_candidate(original: &Path) -> PathBuf {
    let Ok(layout) = spidair_update::Layout::locate() else {
        return original.to_path_buf();
    };
    managed_default(&layout, original)
}

/// [`default_candidate`] for a given layout (the testable half).
pub(super) fn managed_default(layout: &spidair_update::Layout, original: &Path) -> PathBuf {
    if !layout.is_managed(original) {
        return original.to_path_buf();
    }
    let name = original
        .file_name()
        .map_or_else(|| PathBuf::from("spidair"), PathBuf::from);
    let current = layout.current_link().join(name);
    if current.is_file() {
        current
    } else {
        original.to_path_buf()
    }
}

/// Runs the candidate's preflight: it must exit 0 and print its version line. The returned string is the commit it
/// printed. The child gets stdin closed and both pipes, so a candidate that asks something or writes to the terminal
/// cannot touch the operator's screen.
pub(super) fn preflight(candidate: &Path, args: &[OsString], timeout: Duration) -> std::result::Result<String, String> {
    let mut command = Command::new(candidate);
    command
        .args(args)
        .arg(PREFLIGHT_FLAG)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Its own process group on unix: the timeout kills the group, so a candidate that hangs in a command it started
    // (the shell script that says "sleep 30") leaves nothing behind and its pipes close.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("restart refused: {} does not start: {e}", candidate.display()))?;
    let group = child.id();
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= timeout => {
                kill_tree(&mut child, group);
                let err = stderr.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
                return Err(format!(
                    "restart refused: the preflight of {} did not answer within {}s; the old engine keeps running{}",
                    candidate.display(),
                    timeout.as_secs(),
                    tail(&err)
                ));
            }
            Ok(None) => std::thread::sleep(POLL),
            Err(e) => {
                kill_tree(&mut child, group);
                return Err(format!(
                    "restart refused: the preflight of {} could not be waited for: {e}",
                    candidate.display()
                ));
            }
        }
    };
    let out = stdout.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    let err = stderr.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    if !status.success() {
        return Err(format!(
            "restart refused: the preflight of {} failed ({}); the old engine keeps running{}",
            candidate.display(),
            status,
            tail(if err.trim().is_empty() { &out } else { &err })
        ));
    }
    parse_version(&out).ok_or_else(|| {
        format!(
            "restart refused: the preflight of {} printed no version line; the old engine keeps running{}",
            candidate.display(),
            tail(&out)
        )
    })
}

/// Ends a preflight child and everything it started (the process group it leads on unix).
fn kill_tree(child: &mut std::process::Child, group: u32) {
    #[cfg(not(unix))]
    let _ = group;
    #[cfg(unix)]
    {
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(i32::try_from(group).unwrap_or(0)),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Drains a pipe on a thread, so a chatty candidate cannot fill it and block before it exits. The result comes over a
/// channel, so a pipe a stray grandchild keeps open cannot hang the caller after the deadline.
fn drain(pipe: Option<impl Read + Send + 'static>) -> std::sync::mpsc::Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut pipe) = pipe {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).ok();
            text = String::from_utf8_lossy(&bytes).into_owned();
        }
        tx.send(text).ok();
    });
    rx
}

/// The commit in the candidate's `spidair <version> (<commit>)` line, from the first line that has one.
pub(super) fn parse_version(out: &str) -> Option<String> {
    out.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("spidair ")?;
        let open = rest.rfind(" (")?;
        let version = rest[..open].trim();
        let commit = rest[open + 2..].strip_suffix(')')?.trim();
        (!version.is_empty() && !commit.is_empty()).then(|| commit.to_owned())
    })
}

/// The end of the candidate's output, for a refusal: the last lines, capped.
pub(super) fn tail(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(TAIL_LINES);
    let mut out = lines[start..].join("\n");
    if out.chars().count() > TAIL_CHARS {
        out = out.chars().skip(out.chars().count() - TAIL_CHARS).collect();
    }
    format!("\n--- preflight output ---\n{out}")
}

/// The preflight main: the real startup path without the TUI. Argument parsing already happened in `Args`; this loads
/// the config and the models, builds the agent and opens (or resumes) the session exactly as an interactive run does,
/// then prints the version line and returns 0.
pub(crate) async fn preflight_startup(args: &Args) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let env = spidair::config::Env::process();
    let mut config = spidair::config::Config::load(spidair::config::AgentDir::locate()?, env.clone())?;
    config.set_profile(args.profile.clone());
    config.discover_models().await;
    crate::setup::register_llama_swap(&mut config, &env).await;
    crate::external_host::register_external(&mut config, &env).await;
    let _built = crate::setup::build(args, &config, &cwd, Vec::new())?;
    println!("{}", version_line());
    Ok(())
}
