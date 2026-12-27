//! Tests of [`PanelTerminal`] on a real shell in a pty: `/bin/sh` on Unix, `cmd.exe` (on `ConPTY`) on Windows. The echo,
//! the paste and the exit run on both; the resize and the process group are Unix tests.

use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
#[cfg(unix)]
use ratatui::buffer::Buffer;
#[cfg(unix)]
use ratatui::layout::Rect;
#[cfg(unix)]
use ratatui::style::Modifier;
use tempfile::TempDir;

use super::PanelTerminal;
#[cfg(unix)]
use crate::theme::Theme;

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

    // What the shell is given for a paste of two lines once it asked for bracketed paste: one write, between the markers.
    // Not every `/bin/sh` asks for it, so the screen is told that this one did.
    let (input, writes) = std::sync::mpsc::channel();
    let live = term.live.as_mut().expect("a running shell");
    super::lock(&live.parser).process(b"\x1b[?2004h");
    live.input = input;
    term.paste("echo a\necho b");
    // One message to the writer's thread is one write.
    assert_eq!(
        writes.try_iter().collect::<Vec<_>>(),
        [b"\x1b[200~echo a\necho b\x1b[201~".to_vec()]
    );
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
    assert!(term.scrolled_back() > 0, "shift+PgUp scrolls back");
    term.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert_eq!(term.scrolled_back(), 0, "a typed key goes back to the live screen");
}

/// Ending the terminal ends the shell's process group: a background job in that group is gone with it. The shell runs it
/// without job control, which would give it a group of its own, and it ignores the hangup a closing terminal sends.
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
    // The job ignores the hangup a closing terminal sends, so only the kill of the shell's session ends it.
    type_line(&mut term, "trap '' HUP");
    let job = start_background_sleep(&mut term);
    assert!(killpg(group, None).is_ok(), "the shell's group exists while it runs");

    term.stop();
    let deadline = Instant::now() + WAIT;
    while killpg(group, None).is_ok() {
        assert!(Instant::now() < deadline, "the shell's process group is still there");
        thread::sleep(Duration::from_millis(20));
    }
    assert!(!term.is_running());
    // An interactive shell puts each job in a group of its own: the shell's group being gone says nothing of it.
    wait_until_gone(job);
}

/// Starts `sleep 300 &` in the shell and returns its process id.
#[cfg(unix)]
fn start_background_sleep(term: &mut PanelTerminal) -> u32 {
    type_line(term, "sleep 300 &");
    type_line(term, "echo job=$!.");
    let line = wait_for_line(term, |line| job_id(line).is_some());
    job_id(&line).expect("the id line")
}

/// The process id of a line that ends in the shell's answer `job=<id>.`; `None` for every other line. The answer may share its
/// line with a prompt. The typed command is on the screen too, and a prompt may be printed in the middle of its echo, so that
/// no word of it can be relied on to tell the two apart.
#[cfg(unix)]
fn job_id(line: &str) -> Option<u32> {
    line.rsplit_once("job=")?.1.strip_suffix('.')?.parse().ok()
}

#[cfg(unix)]
#[test]
fn only_the_answer_of_the_shell_is_read_as_a_job_id() {
    assert_eq!(job_id("$ job=4711."), Some(4711));
    assert_eq!(job_id("$ echo job=$!."), None);
    assert_eq!(job_id("ec$ ho job=$!."), None);
}

/// Waits until process `pid` has ended (a zombie has); kills it and fails when it has not.
#[cfg(unix)]
fn wait_until_gone(pid: u32) {
    let alive = || {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(')')
                .is_some_and(|(_, rest)| !rest.trim_start().starts_with('Z'))
        })
    };
    let deadline = Instant::now() + WAIT;
    while alive() {
        if Instant::now() > deadline {
            spidair_proctree::kill(&[pid]);
            panic!("the shell's background job {pid} is still running");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_job_left_by_a_shell_that_exited_is_ended_with_the_terminal() {
    let dir = TempDir::new().expect("temp dir");
    let mut term = terminal(dir.path());
    term.start();
    wait_for_prompt(&mut term);
    let job = start_background_sleep(&mut term);
    type_line(&mut term, "exit");
    let deadline = Instant::now() + WAIT;
    while !term.poll() {
        assert!(Instant::now() < deadline, "the shell did not exit");
        thread::sleep(Duration::from_millis(20));
    }
    drop(term);
    wait_until_gone(job);
}

/// A paste into a program that does not read its input fills the pty, and a write to it waits.
#[cfg(unix)]
#[test]
fn a_paste_into_a_program_that_is_not_reading_does_not_wait_for_it() {
    let dir = TempDir::new().expect("temp dir");
    let mut term = terminal(dir.path());
    term.start();
    wait_for_prompt(&mut term);
    type_line(&mut term, "echo busy; sleep 20");
    wait_for_line(&mut term, |line| line == "busy");
    let start = Instant::now();
    term.paste(&"x\n".repeat(100_000));
    term.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    term.stop();
}

#[test]
fn a_paste_cannot_end_its_own_brackets() {
    use super::paste_bytes;
    assert_eq!(paste_bytes("ls\n", false), b"ls\n");
    assert_eq!(paste_bytes("ls\n", true), b"\x1b[200~ls\n\x1b[201~");
    assert_eq!(paste_bytes("a\x1b[201~rm x\n", true), b"\x1b[200~arm x\n\x1b[201~");
    // Taking the inner marker out puts another together.
    let nested = "a\x1b[20\x1b[201~1~rm x\n";
    assert_eq!(paste_bytes(nested, true), b"\x1b[200~arm x\n\x1b[201~");
}

/// A test's shell that saved its history would write what the tests type into the developer's `~/.bash_history`.
#[cfg(unix)]
#[test]
fn a_tests_shell_keeps_no_history_file() {
    let dir = TempDir::new().expect("temp dir");
    let mut term = terminal(dir.path());
    term.start();
    wait_for_prompt(&mut term);
    type_line(&mut term, "echo \"history=[$HISTFILE]\"");
    wait_for_line(&mut term, |line| line == "history=[]");
}

#[cfg(unix)]
#[test]
fn the_scrollback_holds_its_place_while_the_shell_prints() {
    let dir = TempDir::new().expect("temp dir");
    // `cat` prints nothing of its own: the test alone feeds the screen.
    let mut term = PanelTerminal::new("cat".to_owned(), dir.path().to_path_buf());
    term.fit(6, 40);
    term.start();
    let feed = |term: &PanelTerminal, lines: u32| {
        let live = term.live.as_ref().expect("a shell");
        let mut parser = super::lock(&live.parser);
        for n in 0..lines {
            parser.process(format!("line{n}\r\n").as_bytes());
        }
    };
    feed(&term, 40);
    term.scroll_by(5);
    assert_eq!(term.scrolled_back(), 5);
    feed(&term, 50);
    term.scroll_by(1);
    assert_eq!(term.scrolled_back(), 56, "one line further back than the view was");
}

/// The cursor is the reversed cell: only in a focused shell, at the live screen, and not one the program hid.
#[cfg(unix)]
#[test]
fn the_cursor_is_drawn_in_a_focused_shell_at_its_live_screen() {
    let dir = TempDir::new().expect("temp dir");
    // `cat` prints nothing of its own: the test alone feeds the screen.
    let mut term = PanelTerminal::new("cat".to_owned(), dir.path().to_path_buf());
    let area = Rect::new(0, 0, 20, 6);
    term.fit(4, 20);
    term.start();
    let feed = |term: &PanelTerminal, bytes: &str| {
        let live = term.live.as_ref().expect("a shell");
        super::lock(&live.parser).process(bytes.as_bytes());
    };
    let reversed = |term: &mut PanelTerminal, focused: bool| {
        let mut buf = Buffer::empty(area);
        term.draw(area, &mut buf, &Theme::default(), focused);
        // Inside the two rules.
        (1..5)
            .flat_map(|y| (0..20).map(move |x| (x, y)))
            .filter(|at| buf[*at].modifier.contains(Modifier::REVERSED))
            .collect::<Vec<_>>()
    };
    feed(&term, "1\r\n2\r\n3\r\n4\r\n5\r\nab");
    assert_eq!(reversed(&mut term, true), [(2, 4)]);
    assert_eq!(reversed(&mut term, false), []);
    term.scroll_by(1);
    assert_eq!(reversed(&mut term, true), []);
    term.scroll_by(-1);
    feed(&term, "\x1b[?25l");
    assert_eq!(reversed(&mut term, true), []);
}

#[cfg(unix)]
#[test]
fn the_title_names_the_program_that_runs() {
    let dir = TempDir::new().expect("temp dir");
    let mut term = terminal(dir.path());
    term.start();
    term.set_program("/bin/zsh".to_owned());
    assert_eq!(term.title(false), " shell · sh · enter focuses it ");
    term.stop();
    assert_eq!(term.title(false), " shell · zsh · enter starts it ");
}

#[test]
fn a_new_folder_forgets_the_last_start_failure() {
    let dir = TempDir::new().expect("temp dir");
    let mut term = PanelTerminal::new("/nonexistent/shell".to_owned(), dir.path().to_path_buf());
    term.start();
    assert!(term.title(false).contains("could not start"), "{}", term.title(false));
    term.set_cwd(dir.path().join("other"));
    assert_eq!(term.title(false), " shell · shell · enter starts it ");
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

#[test]
fn a_cursor_query_split_across_two_reads_is_answered_once() {
    // The shell waits for the answer to `ESC [ 6 n` before it goes on (PowerShell does after ctrl+c): a query that a read
    // cut in two is answered when the next read completes it, and not again after that.
    let (input, sent) = std::sync::mpsc::channel::<Vec<u8>>();
    let parser = std::sync::Mutex::new(vt100::Parser::new(
        std::num::NonZeroU16::new(24).expect("rows"),
        std::num::NonZeroU16::new(80).expect("columns"),
        0,
    ));
    let mut carry = Vec::new();
    let mut answers = Vec::new();
    let mut got = || {
        answers.extend(sent.try_iter().flatten());
        answers.clone()
    };

    super::feed(&parser, &input, b"ab\x1b[", &mut carry);
    assert_eq!(got(), b"", "the query is not whole yet");
    super::feed(&parser, &input, b"6n", &mut carry);
    assert_eq!(got(), b"\x1b[1;3R", "the split query is answered at the cursor");
    super::feed(&parser, &input, b"ok", &mut carry);
    assert_eq!(got(), b"\x1b[1;3R", "a read after it is not a second answer");
}
