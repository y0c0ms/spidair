//! The Jobs tab's shell in the app: while the shell has the keys, Ctrl+C and Ctrl+D are the shell's (its foreground job's
//! interrupt, its end of input) and no press of them quits spidair. Ctrl+C keeps the prompt's double press when the shell
//! does not have the keys. The shell is a real one in a pty, and the keys go through [`App::handle_terminal`], as the UI
//! loop delivers them (design: `docs/engine/design/jobs-shell.md`, Keys).

use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tempfile::TempDir;

use super::{App, AppCommand};
use crate::panel::side::jobs::JobsView;
use crate::theme::Theme;

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;

/// How long the shell may take to start and print a line. A PowerShell start on a loaded Windows runner took over 10 s
/// (see `panel/side/jobs/shell_tests.rs`).
const SHELL_WAIT: Duration = Duration::from_secs(60);
/// How long the next answer may take, counted from the Ctrl+C on a job that runs 30 s: an interrupt that does nothing
/// takes longer.
const LINE_WAIT: Duration = Duration::from_secs(20);

/// The line that asks the shell for `a * b` and the answer it prints. The typed line does not contain the answer, so the
/// screen shows the answer only when the shell ran the line. Each check uses its own product: an answer printed earlier
/// stays on the screen.
fn product_line(a: u32, b: u32) -> (String, String) {
    let expr = format!("{a}*{b}");
    let line = if cfg!(windows) {
        format!("echo ({expr})")
    } else {
        format!("echo $(({expr}))")
    };
    (line, (a * b).to_string())
}

/// Typed into the shell: prints `333` and then runs a 30 s sleep, so the test can press Ctrl+C on a running job.
#[cfg(not(windows))]
const JOB_LINE: &str = "echo $((111*3)); sleep 30";
#[cfg(windows)]
const JOB_LINE: &str = "echo (111*3); Start-Sleep -Seconds 30";
const JOB_STARTED: &str = "333";

/// A key press through the terminal, as the UI loop delivers it.
fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, mods)), Instant::now())
}

/// Types `text` and then Enter into the focused shell.
fn type_line(app: &mut App, text: &str) {
    for c in text.chars() {
        assert_eq!(press(app, KeyCode::Char(c), NONE), None, "typing {c:?} into the shell");
    }
    assert_eq!(press(app, KeyCode::Enter, NONE), None, "enter in the shell");
}

/// The screen as text, trailing blanks trimmed.
fn screen(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(120, 40)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    (0..40)
        .map(|y| {
            let row: String = (0..120).map(|x| buf[(x, y)].symbol()).collect::<Vec<_>>().concat();
            row.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Ticks and draws until the screen shows `needle`; fails with the screen after `within`.
fn wait_for_screen(app: &mut App, needle: &str, within: Duration) {
    let deadline = Instant::now() + within;
    loop {
        app.tick(Instant::now());
        let shown = screen(app);
        if shown.contains(needle) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the screen never showed {needle:?}:\n{shown}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// An app whose Jobs tab is focused with its shell in `dir`, drawn once so the shell pane is on screen (the first
/// `↑` selects the shell only when the pane is shown).
fn app_with_shell(dir: &std::path::Path) -> App {
    // The worst start on Windows: spidair ignores Ctrl+C (its starter did), and a child would inherit that.
    #[cfg(windows)]
    spidair_testkit::console::ignore_ctrl_c().expect("ignore Ctrl+C");
    let mut app = App::new(Theme::default());
    app.side.select("jobs");
    app.side.set_focused(true);
    app.side
        .view_mut::<JobsView>()
        .expect("the jobs tab")
        .set_shell_cwd(dir.to_path_buf());
    screen(&mut app);
    app
}

/// `↑` from the tab's first row selects the shell and `enter` focuses it: the keys the operator presses.
fn focus_shell(app: &mut App) {
    assert_eq!(press(app, KeyCode::Up, NONE), None);
    assert_eq!(press(app, KeyCode::Enter, NONE), None);
}

/// The shell has started and answers the product `a * b`: its answer is printed only once the shell has read the line, so
/// the wait is the prompt being ready (the line is typed after it).
fn wait_for_shell(app: &mut App, a: u32, b: u32) {
    let (line, answer) = product_line(a, b);
    type_line(app, &line);
    wait_for_screen(app, &answer, SHELL_WAIT);
}

#[test]
fn ctrl_c_reaches_the_focused_shell_and_interrupts_its_job() {
    let dir = TempDir::new().expect("temp dir");
    let mut app = app_with_shell(dir.path());
    focus_shell(&mut app);
    wait_for_shell(&mut app, 271, 828);

    let (line, answer) = product_line(314, 159);
    interrupt_job(&mut app, JOB_LINE, &line, &answer);
}

/// Every shell the Shell setting offers on Windows stops its job on Ctrl+C, a program of Windows (`ping`) as well as the
/// shell's own `sleep`. PowerShell and cmd are on every Windows; Git Bash is checked where it is installed.
#[cfg(windows)]
#[test]
fn ctrl_c_interrupts_the_job_of_cmd_powershell_and_git_bash() {
    use crate::panel::side::jobs::shell_detect::{detected, shell_name};

    const PING: &str = "ping -n 30 127.0.0.1";
    let mut checked = Vec::new();
    for program in &detected().choices {
        let name = shell_name(program);
        let (ready, jobs, next) = match name.as_str() {
            "cmd" => (
                "set /a 271*828",
                vec![format!("set /a 111*3 & {PING} >nul")],
                "set /a 314*159",
            ),
            "Windows PowerShell" | "PowerShell 7" => (
                "echo (271*828)",
                vec![JOB_LINE.to_owned(), format!("echo (111*3); {PING} | Out-Null")],
                "echo (314*159)",
            ),
            "Git Bash" => (
                "echo $((271*828))",
                vec![
                    "echo $((111*3)); sleep 30".to_owned(),
                    format!("echo $((111*3)); {PING} >/dev/null"),
                ],
                "echo $((314*159))",
            ),
            _ => continue,
        };
        for job in jobs {
            let dir = TempDir::new().expect("temp dir");
            let mut app = app_with_shell(dir.path());
            app.side
                .view_mut::<JobsView>()
                .expect("the jobs tab")
                .set_shell_program(program.clone());
            focus_shell(&mut app);
            type_line(&mut app, ready);
            wait_for_screen(&mut app, "224388", SHELL_WAIT);
            let took = interrupt_job(&mut app, &job, next, "49926");
            println!("{name}: {job:?} stopped, next answer {took:?} after ctrl+c");
        }
        checked.push(name);
    }
    for name in ["cmd", "Windows PowerShell"] {
        assert!(checked.iter().any(|c| c == name), "{name} was not checked: {checked:?}");
    }
}

/// `job` prints [`JOB_STARTED`] and then runs 30 s in the focused shell. Ctrl+C interrupts it: `line` typed after it is
/// answered with `answer` well before the job's end. Returns the time from the Ctrl+C to the answer.
fn interrupt_job(app: &mut App, job: &str, line: &str, answer: &str) -> Duration {
    type_line(app, job);
    wait_for_screen(app, JOB_STARTED, SHELL_WAIT);
    // The answer prints before the job starts: a moment lets the job start before the interrupt.
    thread::sleep(Duration::from_millis(300));
    let before = pane_text(&screen(app));
    // The clock starts at the interrupt: the waits below also end when the job ends by itself.
    let interrupted = Instant::now();
    assert_eq!(
        press(app, KeyCode::Char('c'), CTRL),
        None,
        "Ctrl+C in the focused shell is the shell's, and quits nothing"
    );
    assert!(!app.quit, "spidair keeps running after the shell's Ctrl+C");
    wait_for_shell_to_settle(app, &before);
    type_line(app, line);
    wait_for_screen(app, answer, SHELL_WAIT);
    let took = interrupted.elapsed();
    assert!(
        took < LINE_WAIT,
        "{job:?}: the next line was answered {took:?} after ctrl+c: the job was not interrupted"
    );
    took
}

/// The text of the shell pane: the right column of the screen (the pane and the rows under it), trailing blanks trimmed.
fn pane_text(screen: &str) -> String {
    screen
        .lines()
        .filter_map(|line| line.rsplit_once('┃').map(|(_, pane)| pane.trim_end()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Draws until the pane has changed from `before` (the shell has answered the interrupt) and has stopped changing for
/// 400 ms: the shell is back at its prompt and idle. A key typed before that is lost: the Windows console discards the
/// input queued while it handles a ^C (see the change record), so the test types the next line only after this.
fn wait_for_shell_to_settle(app: &mut App, before: &str) {
    let deadline = Instant::now() + SHELL_WAIT;
    let mut last = pane_text(&screen(app));
    let mut since = Instant::now();
    loop {
        thread::sleep(Duration::from_millis(20));
        let now = pane_text(&screen(app));
        if now != last {
            last = now;
            since = Instant::now();
        }
        if last != before && since.elapsed() >= Duration::from_millis(400) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the shell did not settle after the interrupt; its pane:\n{last}"
        );
    }
}

#[test]
fn double_ctrl_c_and_ctrl_d_in_the_focused_shell_never_quit() {
    let dir = TempDir::new().expect("temp dir");
    let mut app = app_with_shell(dir.path());
    focus_shell(&mut app);
    wait_for_shell(&mut app, 271, 828);

    // Two presses within the quit window: both go to the shell, and the second is no quit.
    let before = pane_text(&screen(&mut app));
    assert_eq!(press(&mut app, KeyCode::Char('c'), CTRL), None, "first Ctrl+C");
    wait_for_shell_to_settle(&mut app, &before);
    let before = pane_text(&screen(&mut app));
    assert_eq!(press(&mut app, KeyCode::Char('c'), CTRL), None, "second Ctrl+C");
    wait_for_shell_to_settle(&mut app, &before);
    assert!(!app.quit, "two Ctrl+C in the focused shell quit nothing");
    wait_for_shell(&mut app, 314, 159);

    // Ctrl+D at the shell's empty prompt ends the shell (its end of input), and spidair stays. A shell that ignores
    // Ctrl+D stays up; Enter starts the shell again only when it has ended.
    assert_eq!(press(&mut app, KeyCode::Char('d'), CTRL), None, "first Ctrl+D");
    assert_eq!(press(&mut app, KeyCode::Char('d'), CTRL), None, "second Ctrl+D");
    assert!(!app.quit, "two Ctrl+D in the focused shell quit nothing");
    let settle = Instant::now() + Duration::from_secs(2);
    while Instant::now() < settle && !screen(&mut app).contains("ended, enter to restart") {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        press(&mut app, KeyCode::Enter, NONE),
        None,
        "enter (a restart when the shell ended)"
    );
    wait_for_shell(&mut app, 162, 4);
    assert!(!app.quit, "spidair runs on after Ctrl+D in the shell");
}

#[test]
fn ctrl_c_without_the_shell_focus_still_quits_on_the_second_press() {
    // The prompt has the keys: the first Ctrl+C keeps the text, the second within the window quits.
    let mut app = App::new(Theme::default());
    assert_eq!(
        press(&mut app, KeyCode::Char('c'), CTRL),
        None,
        "first Ctrl+C at the prompt"
    );
    assert_eq!(
        press(&mut app, KeyCode::Char('c'), CTRL),
        Some(AppCommand::Quit),
        "second Ctrl+C at the prompt quits"
    );

    // The Jobs tab has the keys, its rows (not its shell): the same double press quits.
    let mut rows = App::new(Theme::default());
    rows.side.select("jobs");
    rows.side.set_focused(true);
    assert_eq!(
        press(&mut rows, KeyCode::Char('c'), CTRL),
        None,
        "first Ctrl+C on the rows"
    );
    assert_eq!(
        press(&mut rows, KeyCode::Char('c'), CTRL),
        Some(AppCommand::Quit),
        "second Ctrl+C on the rows quits"
    );
}

/// The keys the app uses elsewhere (Ctrl+P, Ctrl+F) are the focused shell's, until a question comes: then the question
/// has the keys.
#[test]
fn a_focused_shell_keeps_its_keys_until_a_question_comes() {
    let dir = TempDir::new().expect("temp dir");
    let mut app = app_with_shell(dir.path());
    focus_shell(&mut app);
    wait_for_shell(&mut app, 17, 19);
    assert_eq!(press(&mut app, KeyCode::Char('p'), CTRL), None);
    assert_eq!(press(&mut app, KeyCode::Char('f'), CTRL), None);
    assert_eq!(app.side.current_id(), Some("jobs"), "Ctrl+P opened no file search");
    assert!(!app.find_takes_keys(), "Ctrl+F opened no find bar");

    let (reply, mut answer) = tokio::sync::oneshot::channel();
    let (title, message) = ("Sure?".to_owned(), String::new());
    app.handle_ui(super::UiRequest::Confirm { title, message, reply }, Instant::now());
    assert_eq!(press(&mut app, KeyCode::Char('c'), CTRL), None);
    assert_eq!(
        press(&mut app, KeyCode::Char('c'), CTRL),
        Some(AppCommand::Quit),
        "Ctrl+C is the app's again with a question in front"
    );
    assert_eq!(press(&mut app, KeyCode::Char('y'), NONE), None);
    assert_eq!(answer.try_recv(), Ok(true), "the question took the key");
}
