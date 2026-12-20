//! Tests of [`PanelTerminal`] on a real shell in a pty: `/bin/sh` on Unix, `cmd.exe` (on `ConPTY`) on Windows. The echo,
//! the paste and the exit run on both; the resize and the process group are Unix tests.

use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tempfile::TempDir;

use super::PanelTerminal;

/// How long a test waits for the shell to print what it was asked for.
const WAIT: Duration = Duration::from_secs(10);

fn shell_program() -> &'static str {
    if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }
}

fn terminal(cwd: &Path) -> PanelTerminal {
    PanelTerminal::new(shell_program().to_owned(), cwd.to_path_buf())
}

fn type_line(term: &mut PanelTerminal, line: &str) {
    for c in line.chars() {
        term.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    term.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
}

/// Polls the shell's screen until a line of it satisfies `want`; the line found is returned. Panics at the deadline.
fn wait_for_line(term: &mut PanelTerminal, want: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        term.poll();
        if let Some(line) = term.text().lines().map(str::trim_end).find(|line| want(line)) {
            return line.to_owned();
        }
        assert!(
            Instant::now() < deadline,
            "the shell did not print it; screen:\n{}",
            term.text()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// Waits for the shell's first output, its prompt. Input typed before the shell is up lands ahead of the prompt, so the
/// output of the command shows after the prompt on its line (`$ pasted`) and [`wait_for_line`] misses it.
fn wait_for_prompt(term: &mut PanelTerminal) {
    wait_for_line(term, |line| !line.is_empty());
}

#[test]
fn shell_output_reaches_the_screen() {
    let dir = TempDir::new().expect("temp dir");
    let mut term = terminal(dir.path());
    term.start();
    wait_for_prompt(&mut term);
    assert!(term.is_running(), "the shell started");
    type_line(&mut term, "echo hi");
    // The typed command shows as `… echo hi`; the output is a line of its own, `hi`.
    wait_for_line(&mut term, |line| line == "hi");
}

#[test]
fn paste_is_one_write_into_the_shell() {
    let dir = TempDir::new().expect("temp dir");
    let mut term = terminal(dir.path());
    term.start();
    wait_for_prompt(&mut term);
    // A shell at its prompt has bracketed paste on, so a `\r` in the paste would be text: the Enter is a key of its own.
    term.paste("echo pasted");
    wait_for_line(&mut term, |line| line.ends_with("echo pasted"));
    term.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    wait_for_line(&mut term, |line| line == "pasted");
}

#[test]
fn a_shell_that_exits_keeps_its_screen_and_says_so() {
    let dir = TempDir::new().expect("temp dir");
    let mut term = terminal(dir.path());
    term.start();
    wait_for_prompt(&mut term);
    type_line(&mut term, "echo bye");
    wait_for_line(&mut term, |line| line == "bye");
    type_line(&mut term, "exit");
    let deadline = Instant::now() + WAIT;
    while !term.poll() {
        assert!(Instant::now() < deadline, "the shell did not exit");
        thread::sleep(Duration::from_millis(20));
    }
    assert!(!term.is_running());
    let name = if cfg!(windows) { "cmd" } else { "sh" };
    assert_eq!(term.title(true), format!(" shell · {name} ended, enter to restart "));
    assert!(
        term.text().lines().any(|line| line.trim_end() == "bye"),
        "the last screen stays"
    );
}

#[cfg(unix)]
#[test]
fn the_shell_follows_the_pane_size() {
    let dir = TempDir::new().expect("temp dir");
    let mut term = terminal(dir.path());
    term.fit(5, 20);
    term.start();
    wait_for_prompt(&mut term);
    type_line(&mut term, "stty size");
    wait_for_line(&mut term, |line| line == "5 20");
    term.fit(7, 30);
    type_line(&mut term, "stty size");
    wait_for_line(&mut term, |line| line == "7 30");
}

#[test]
fn shift_page_up_scrolls_the_scrollback_and_typing_returns_to_the_live_screen() {
    let dir = TempDir::new().expect("temp dir");
    let mut term = terminal(dir.path());
    term.fit(6, 40);
    term.start();
    wait_for_prompt(&mut term);
    type_line(
        &mut term,
        if cfg!(windows) {
            "for /L %i in (1,1,60) do @echo line%i"
        } else {
            "seq 1 60"
        },
    );
    let last = if cfg!(windows) { "line60" } else { "60" };
    wait_for_line(&mut term, |line| line == last);
    term.key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::SHIFT));
    assert!(term.scroll > 0, "shift+PgUp scrolls back");
    term.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert_eq!(term.scroll, 0, "a typed key goes back to the live screen");
}

/// Ending the terminal ends the shell's process group: the background job the shell started is gone with it.
#[cfg(unix)]
#[test]
fn stopping_the_terminal_ends_the_shells_process_group() {
    use nix::sys::signal::killpg;
    use nix::unistd::Pid;

    let dir = TempDir::new().expect("temp dir");
    let mut term = terminal(dir.path());
    term.start();
    wait_for_prompt(&mut term);
    let shell = term
        .live
        .as_mut()
        .and_then(|live| live.child.process_id())
        .expect("a shell pid");
    let group = Pid::from_raw(i32::try_from(shell).expect("pid fits"));
    type_line(&mut term, "sleep 300 &");
    type_line(&mut term, "echo started");
    // The output may share its line with the prompt the shell prints after the background job (`$ started`).
    wait_for_line(&mut term, |line| line.ends_with("started") && !line.contains("echo"));
    assert!(killpg(group, None).is_ok(), "the shell's group exists while it runs");

    term.stop();
    let deadline = Instant::now() + WAIT;
    while killpg(group, None).is_ok() {
        assert!(Instant::now() < deadline, "the shell's process group is still there");
        thread::sleep(Duration::from_millis(20));
    }
    assert!(!term.is_running());
}

/// A shell that asks for the cursor position (`ConPTY` does at its start) gets its answer on its input: the script reads
/// exactly the six bytes of `ESC [ row ; col R` and prints their count.
#[cfg(unix)]
#[test]
fn a_cursor_position_query_is_answered_on_the_shells_input() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().expect("temp dir");
    let script = dir.path().join("query.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\nstty raw -echo\nprintf '\\033[6n'\ndd bs=6 count=1 2>/dev/null | wc -c | tr -d ' '\n",
    )
    .expect("script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("mode");
    let mut term = PanelTerminal::new(script.to_string_lossy().into_owned(), dir.path().to_path_buf());
    term.start();
    wait_for_line(&mut term, |line| line == "6");
}

/// A writer that keeps the bytes the shell is answered with.
struct Answers(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Answers {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_cursor_query_split_across_two_reads_is_answered_once() {
    // The shell waits for the answer to `ESC [ 6 n` before it goes on (PowerShell does after ctrl+c): a query that a read
    // cut in two is answered when the next read completes it, and not again after that.
    let answers = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let writer: std::sync::Mutex<Box<dyn std::io::Write + Send>> =
        std::sync::Mutex::new(Box::new(Answers(std::sync::Arc::clone(&answers))));
    let parser = std::sync::Mutex::new(vt100::Parser::new(
        std::num::NonZeroU16::new(24).expect("rows"),
        std::num::NonZeroU16::new(80).expect("columns"),
        0,
    ));
    let mut carry = Vec::new();
    let got = |answers: &std::sync::Arc<std::sync::Mutex<Vec<u8>>>| {
        answers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    };

    super::feed(&parser, &writer, b"ab\x1b[", &mut carry);
    assert_eq!(got(&answers), b"", "the query is not whole yet");
    super::feed(&parser, &writer, b"6n", &mut carry);
    assert_eq!(got(&answers), b"\x1b[1;3R", "the split query is answered at the cursor");
    super::feed(&parser, &writer, b"ok", &mut carry);
    assert_eq!(got(&answers), b"\x1b[1;3R", "a read after it is not a second answer");
}
