//! The `spidair` binary in a pseudo-terminal, against the Anthropic mock: interactive mode end to end. The screen is
//! read through a terminal parser (`vt100`), so the tests see what a user sees: the footer, the streamed reply, the
//! tool card, the abort label. Keys are bytes written to the pty; the mock records the requests the agent sends.
//!
//! Unix (pseudo-terminals) and Windows (`ConPTY`). Each test has its own temp dirs; the child's environment has no credentials of the
//! operator: the mock's models.json carries a dummy key, as the other e2e tests do.
#![cfg(any(unix, windows))]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, ExitStatus, MasterPty, PtySize, native_pty_system};
use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};

use crate::support::mock as loop_mock;

pub(crate) const COLS: u16 = 120;
pub(crate) const ROWS: u16 = 36;
/// How long any single step may take before the test fails.
pub(crate) const WAIT: Duration = Duration::from_secs(15);
/// How often the screen is read while waiting.
pub(crate) const POLL: Duration = Duration::from_millis(20);
/// The built-in Anthropic model the footer shows.
pub(crate) const MODEL: &str = "claude-sonnet-4-5";
/// A second model of the same provider, refused for subagents by [`Harness::refuse_one_model`].
const REFUSED: &str = "claude-haiku-4-5";
/// The branch of the temp repository the footer shows.
pub(crate) const BRANCH: &str = "pty-test";
/// Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
pub(crate) const ESC: &[u8] = b"\x1b";
pub(crate) const ENTER: &[u8] = b"\r";
const CTRL_C: &[u8] = b"\x03";
/// Ctrl+O: expand or collapse tool output (app.tools.expand).
const CTRL_O: &[u8] = b"\x0f";
/// The footer's hint after the first Ctrl+C while idle.
/// Shared by the frame hint (" ctrl+c again to quit · prompt kept ") and the narrow-terminal notice.
const QUIT_HINT: &str = "ctrl+c again to quit";
/// Reads of the same file the looping model asks for, one per response, before it answers "done".
const LOOP_CALLS: usize = 6;
/// The start of loop-guard's refusal text (the tool error the model gets).
const REFUSAL: &str = "Loop guard: blocked";

/// A temp home, agent dir and working dir (a git repository on [`BRANCH`]), and the mock with its script. The mock is
/// served by its own runtime, which lives as long as the harness.
pub(crate) struct Harness {
    root: tempfile::TempDir,
    pub(crate) cwd: PathBuf,
    pub(crate) agent: PathBuf,
    pub(crate) mock: MockAnthropic,
    runtime: tokio::runtime::Runtime,
}

impl Harness {
    pub(crate) fn new(script: Vec<Reply>) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mock = runtime.block_on(MockAnthropic::start(script));
        let root = tempfile::Builder::new().prefix("interactive-pty").tempdir().unwrap();
        let (home, agent, cwd) = (
            root.path().join("home"),
            root.path().join("agent"),
            root.path().join("cwd"),
        );
        for dir in [&home, &agent, &cwd] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let cwd = canonical(&cwd);
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY,
            "modelOverrides": {MODEL: {"subagent": true}}}}});
        std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        std::fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
        init_repo(&cwd);
        Self {
            root,
            cwd,
            agent,
            mock,
            runtime,
        }
    }

    /// Points models.json at the mock with two models: `claude-sonnet-4-5` (A, marked `[sub]` by
    /// `modelOverrides.<id>.subagent: true` — the flag the `/model` panel's Ctrl+D writes) and `claude-haiku-4-5` (B, not
    /// marked, so refused). The session keeps starting on A, so the caller is a marked model throughout.
    fn refuse_one_model(&self) {
        self.refuse_one_model_at(&self.mock.base_url());
    }

    /// [`Harness::refuse_one_model`] for a mock that is not the scripted one (a route).
    fn refuse_one_model_at(&self, base_url: &str) {
        let models = json!({"providers": {"anthropic": {
            "baseUrl": base_url,
            "apiKey": DUMMY_KEY,
            "models": [{"id": MODEL}, {"id": REFUSED}],
            "modelOverrides": {MODEL: {"subagent": true}}
        }}});
        std::fs::write(self.agent.join("models.json"), models.to_string()).unwrap();
    }

    /// Writes the subagent settings file a spawn is pointed at: the mode decides how deep a chain of runs may go.
    fn settings_file(&self, subagents: &Value) -> PathBuf {
        let path = self.root.path().join("spidair.config.json");
        std::fs::write(&path, json!({"subagents": subagents}).to_string()).unwrap();
        path
    }

    /// The `events.jsonl` of the run in `dir` (the runner logs every event of a child there), as one string.
    fn events(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("events.jsonl")).unwrap_or_default()
    }

    /// The run directories a process of this agent dir started: one per `subagent` launch that got as far as a run.
    fn runs(&self) -> Vec<String> {
        let dir = self.agent.join("subagents").join("runs");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut runs: Vec<String> = entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        runs.sort();
        runs
    }

    /// Replaces the scripted mock with a route that answers by the request: the scripted one answers a tool call and
    /// then text, so a loop of calls needs this. Points models.json at it; the returned mock records the requests.
    pub(crate) fn route(&self, route: impl Fn(&Value) -> loop_mock::Reply + Send + Sync + 'static) -> loop_mock::Mock {
        let mock = self.runtime.block_on(loop_mock::Mock::start(route));
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY,
            "modelOverrides": {MODEL: {"subagent": true}}}}});
        std::fs::write(self.agent.join("models.json"), models.to_string()).unwrap();
        mock
    }

    /// Starts `spidair` with `args` in the pty, in the working dir.
    pub(crate) fn spawn(&self, args: &[&str]) -> Term {
        self.spawn_with(args, &[])
    }

    /// A copy of the running `spidair` beside the harness's dirs: another build (a different file on disk) that
    /// `/restart` and `restart_engine` can hand the session over to.
    pub(crate) fn second_build(&self) -> PathBuf {
        let path = self.root.path().join("spidair-next");
        std::fs::copy(binary(), &path).unwrap();
        path
    }

    /// [`Harness::spawn`], with `extra` set in the child's environment (the subagent settings file, for a lead run).
    pub(crate) fn spawn_with(&self, args: &[&str], extra: &[(&str, &str)]) -> Term {
        self.spawn_sized(args, extra, COLS, ROWS)
    }

    /// [`Harness::spawn_with`] for another program than the `spidair` binary: a test binary that runs the app with a
    /// test-only extension (see `slow_subscriber_pty`).
    pub(crate) fn spawn_program(&self, program: &str, args: &[&str], extra: &[(&str, &str)]) -> Term {
        let home = self.root.path().join("home");
        spawn_program(
            program,
            &Dirs {
                home: &home,
                agent: &self.agent,
                cwd: &self.cwd,
            },
            args,
            extra,
            COLS,
            ROWS,
        )
    }

    /// `spidair` in a pty that nobody reads or answers but the caller, who can close it.
    #[cfg(target_os = "linux")]
    pub(crate) fn spawn_bare(&self) -> (Box<dyn Child + Send + Sync>, Box<dyn MasterPty + Send>) {
        let home = self.root.path().join("home");
        let dirs = Dirs {
            home: &home,
            agent: &self.agent,
            cwd: &self.cwd,
        };
        start(&binary(), &dirs, &[], &[], COLS, ROWS)
    }

    /// [`Harness::spawn_with`] in a `cols` by `rows` terminal.
    pub(crate) fn spawn_sized(&self, args: &[&str], extra: &[(&str, &str)], cols: u16, rows: u16) -> Term {
        let home = self.root.path().join("home");
        spawn_term(
            &Dirs {
                home: &home,
                agent: &self.agent,
                cwd: &self.cwd,
            },
            args,
            extra,
            cols,
            rows,
        )
    }
}

/// The directories of a started `spidair`: its HOME, its agent dir and its working dir.
pub(crate) struct Dirs<'a> {
    pub(crate) home: &'a Path,
    pub(crate) agent: &'a Path,
    pub(crate) cwd: &'a Path,
}

/// Starts `spidair` in a pty over `dirs`. `extra` is set in its environment on top of the test defaults; `cols` by `rows`
/// is the terminal size.
pub(crate) fn spawn_term(dirs: &Dirs<'_>, args: &[&str], extra: &[(&str, &str)], cols: u16, rows: u16) -> Term {
    spawn_program(&binary(), dirs, args, extra, cols, rows)
}

/// [`spawn_term`] for the program `program`.
pub(crate) fn spawn_program(
    program: &str,
    dirs: &Dirs<'_>,
    args: &[&str],
    extra: &[(&str, &str)],
    cols: u16,
    rows: u16,
) -> Term {
    let (child, master) = start(program, dirs, args, extra, cols, rows);
    let screen = Arc::new(Mutex::new(vt100::Parser::new(
        NonZeroU16::new(rows).unwrap(),
        NonZeroU16::new(cols).unwrap(),
        0,
    )));
    let input = Arc::new(Mutex::new(master.take_writer().unwrap()));
    let output = master.try_clone_reader().unwrap();
    let raw = Arc::new(Mutex::new(Vec::new()));
    // The answers to the app's queries go through their own writer: the pump keeps reading the output while a test's
    // write blocks on a full input queue, which the app cannot drain while its output is backed up (a deadlock).
    let (answers_tx, answers_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let answer_input = Arc::clone(&input);
    thread::spawn(move || {
        for reply in answers_rx {
            write_input(&answer_input, &reply);
        }
    });
    let pump_screen = Arc::clone(&screen);
    let pump_raw = Arc::clone(&raw);
    let is_set = |wanted: &str| extra.iter().any(|(name, _)| *name == wanted);
    let more: MoreAnswers = if is_set(PICTURES) {
        picture_answers
    } else if is_set(KEY_RELEASES) {
        key_release_answers
    } else {
        |_| Vec::new()
    };
    thread::spawn(move || pump(whole_frames(output), &pump_screen, &pump_raw, &answers_tx, more));
    Term {
        child,
        input,
        master,
        screen,
        raw,
        log: dirs.agent.join("spidair.log"),
    }
}

/// The program in a new pty: the child, and the terminal's end of it.
fn start(
    program: &str,
    dirs: &Dirs<'_>,
    args: &[&str],
    extra: &[(&str, &str)],
    cols: u16,
    rows: u16,
) -> (Box<dyn Child + Send + Sync>, Box<dyn MasterPty + Send>) {
    let (home, agent, cwd) = (dirs.home, dirs.agent, dirs.cwd);
    let size = PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    };
    let pair = native_pty_system().openpty(size).unwrap();
    let mut cmd = CommandBuilder::new(program);
    cmd.args(args);
    cmd.cwd(cwd);
    cmd.env("HOME", home);
    cmd.isolate_state(home);
    #[cfg(windows)]
    {
        // The engine's home is the profile and the app data dirs on Windows (as `windows_conpty` sets them).
        for var in ["USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
            cmd.env(var, home);
        }
    }
    cmd.env("SPIDAIR_AGENT_DIR", agent);
    cmd.env("TERM", "xterm-256color");
    #[cfg(windows)]
    {
        // The engine's input trace (the key records it read) goes to spidair.log, which a failing wait shows.
        cmd.env("SPIDAIR_INPUT_TRACE", "1");
    }
    // The boot animation is for people at a terminal; these tests script the first screen.
    cmd.env("SPIDAIR_BOOT", "0");
    for var in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_OAUTH_TOKEN",
        "SPIDAIR_CONFIG",
        "SPIDAIR_SUBAGENT_DEPTH",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        // The terminal the developer runs the tests in (herdr, kitty, WezTerm, Windows Terminal) is not the test's: the
        // image probe asks a terminal the environment says answers, and the test's pty never does.
        "TERM_PROGRAM",
        "KITTY_WINDOW_ID",
        "HERDR_ENV",
        "WT_SESSION",
    ] {
        cmd.env_remove(var);
    }
    for (key, value) in extra {
        cmd.env(key, value);
    }
    let child = pair.slave.spawn_command(cmd).unwrap();
    drop(pair.slave);
    (child, pair.master)
}

/// The built `spidair` binary the pty tests run (nextest's copy, else cargo's).
pub(crate) fn binary() -> String {
    std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned())
}

/// The canonical form of `dir`. On Windows `canonicalize` gives the verbatim form (`\\?\C:\...`), which the engine does not
/// print, so a test that looks for its working dir on the screen gets the plain form.
fn canonical(dir: &Path) -> PathBuf {
    let canonical = dir.canonicalize().unwrap();
    match canonical.to_str().and_then(|path| path.strip_prefix(r"\\?\")) {
        Some(plain) if cfg!(windows) => PathBuf::from(plain),
        _ => canonical,
    }
}

/// `git init` on [`BRANCH`] with one commit (an unborn branch has no name to show). The git environment of the test
/// process is dropped, so the commands act on the temp dir only.
pub(crate) fn init_repo(dir: &Path) {
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.name=spidair test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["-c", &format!("init.defaultBranch={BRANCH}"), "init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "init"]);
}

/// A running `spidair` in a pty: its input, and its screen as the terminal parser sees it.
pub(crate) struct Term {
    child: Box<dyn Child + Send + Sync>,
    /// Shared with the reader thread, which answers the terminal queries.
    input: Arc<Mutex<Box<dyn Write + Send>>>,
    /// Kept open: dropping the master ends the pty.
    master: Box<dyn MasterPty + Send>,
    screen: Arc<Mutex<vt100::Parser>>,
    /// Every byte the app wrote, in order (the screen parser drops what it does not draw: an OSC 52 copy, the
    /// keyboard flags), so a test can read a sequence the screen does not show.
    raw: Arc<Mutex<Vec<u8>>>,
    /// The engine's log in its agent dir (`spidair.log`): a failing wait shows it, with the input the engine read.
    log: PathBuf,
}

impl Term {
    /// The engine's log so far (empty before it writes one).
    pub(crate) fn log_text(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    pub(crate) fn screen(&self) -> String {
        let parser = self.screen.lock().unwrap_or_else(PoisonError::into_inner);
        let screen = parser.screen();
        // Row by row: `contents()` joins two rows when the first was written to its last column without a move to the next, which
        // ConPTY does now and then. A button of the second row then stood 200 columns too far right.
        let rows: Vec<String> = screen.rows(0, screen.size().1.get()).collect();
        rows.join("\n").trim_end_matches('\n').to_owned()
    }

    /// Everything the app has written so far, as text (invalid UTF-8 replaced).
    pub(crate) fn raw(&self) -> String {
        let raw = self.raw.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&raw).into_owned()
    }

    pub(crate) fn send(&mut self, bytes: &[u8]) {
        write_input(&self.input, bytes);
    }

    /// [`Term::send`] with a deadline: false when the write has not finished within [`WAIT`], which is what a child that
    /// stopped reading its terminal looks like (the pty's input queue is full). The write thread stays blocked; the
    /// child's exit (the `Term` drop) releases it.
    pub(crate) fn send_within_wait(&self, bytes: &[u8]) -> bool {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let input = Arc::clone(&self.input);
        let bytes = bytes.to_vec();
        thread::spawn(move || {
            let mut input = input.lock().unwrap_or_else(PoisonError::into_inner);
            let written = input.write_all(&bytes).and_then(|()| input.flush());
            done_tx.send(written.is_ok()).ok();
        });
        // A write that fails (the child has exited: the pty is closed) answers at once; only a blocked one waits.
        matches!(done_rx.recv_timeout(WAIT), Ok(true))
    }

    /// The pid of the child, for reading its terminal's input queue.
    pub(crate) fn pid(&self) -> Option<u32> {
        self.child.process_id()
    }

    /// True while the child has not exited.
    pub(crate) fn is_running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// The child's exit code once it has exited (`None` while it runs).
    pub(crate) fn exit_code(&mut self) -> Option<u32> {
        self.child.try_wait().unwrap().map(|status| status.exit_code())
    }

    /// Resizes the terminal: the pty and the screen the parser reads, so the child gets SIGWINCH as a real resize does.
    pub(crate) fn resize(&self, cols: u16, rows: u16) {
        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut parser = self.screen.lock().unwrap_or_else(PoisonError::into_inner);
        parser.set_size(NonZeroU16::new(rows).unwrap(), NonZeroU16::new(cols).unwrap());
    }

    /// Types `text` and presses Enter.
    pub(crate) fn type_line(&mut self, text: &str) {
        self.type_text(text);
        self.send(ENTER);
    }

    /// Types `text`. On Windows it returns once the app has read it: the console gives no key its time, so an Enter in one read
    /// with the text before it is the line end of a paste, and does not submit.
    pub(crate) fn type_text(&mut self, text: &str) {
        #[cfg(windows)]
        let before = self.keys_read();
        self.send(text.as_bytes());
        #[cfg(windows)]
        self.wait_until_read(before + 2 * text.chars().count());
    }

    /// The key presses and releases the app has read so far, by its input trace.
    #[cfg(windows)]
    fn keys_read(&self) -> usize {
        self.log_text().lines().filter_map(events_of_a_read).sum()
    }

    /// Waits until the app has read `count` key presses and releases.
    #[cfg(windows)]
    fn wait_until_read(&self, count: usize) {
        let deadline = Instant::now() + WAIT;
        while self.keys_read() < count {
            assert!(
                Instant::now() < deadline,
                "{} of {count} keys read:\n{}\nspidair.log:\n{}",
                self.keys_read(),
                self.screen(),
                self.log_text()
            );
            thread::sleep(POLL);
        }
    }

    /// Waits until the screen has not changed for `quiet`; panics when it keeps changing for [`WAIT`].
    pub(crate) fn wait_settled(&self, quiet: Duration) {
        let deadline = Instant::now() + WAIT;
        let mut last = self.screen();
        let mut changed_at = Instant::now();
        loop {
            thread::sleep(POLL);
            let screen = self.screen();
            if screen != last {
                last = screen;
                changed_at = Instant::now();
            } else if changed_at.elapsed() >= quiet {
                return;
            }
            assert!(Instant::now() < deadline, "the screen kept changing:\n{last}");
        }
    }

    /// Waits until the screen shows `text`; panics with the screen when it does not within [`WAIT`].
    pub(crate) fn wait_for(&self, text: &str) {
        self.wait_within(text, WAIT);
    }

    /// [`Term::wait_for`] for `within` instead of [`WAIT`] (what comes after a pause of the engine).
    pub(crate) fn wait_within(&self, text: &str, within: Duration) {
        let deadline = Instant::now() + within;
        loop {
            let screen = self.screen();
            if screen.contains(text) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{text:?} not on the screen within {within:?}:\n{screen}\nspidair.log:\n{}",
                self.log_text()
            );
            thread::sleep(POLL);
        }
    }

    /// Waits until the screen no longer shows `text`; panics with the screen when it still does after [`WAIT`].
    pub(crate) fn wait_until_gone(&self, text: &str) {
        let deadline = Instant::now() + WAIT;
        loop {
            let screen = self.screen();
            if !screen.contains(text) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{text:?} still on the screen after {WAIT:?}:\n{screen}"
            );
            thread::sleep(POLL);
        }
    }

    /// Waits until the app's output so far contains `text`, a sequence the screen does not draw (an OSC 52 copy); panics
    /// with the output when it does not within [`WAIT`].
    pub(crate) fn wait_for_raw(&self, text: &str) {
        let deadline = Instant::now() + WAIT;
        loop {
            let raw = self.raw();
            if raw.contains(text) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{text:?} not written within {WAIT:?}:\n{raw}"
            );
            thread::sleep(POLL);
        }
    }

    /// Waits until the child has exited; its exit status.
    fn wait_exit(&mut self, within: Duration) -> ExitStatus {
        let deadline = Instant::now() + within;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "still running after {within:?}:\n{}",
                self.screen()
            );
            thread::sleep(POLL);
        }
    }

    /// Ctrl+C twice, the second within the quit window: the app exits with status 0.
    pub(crate) fn quit(&mut self) {
        self.send(CTRL_C);
        self.wait_for(QUIT_HINT);
        self.send(CTRL_C);
        let status = self.wait_exit(Duration::from_secs(5));
        assert!(status.success(), "exit status {status:?}");
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        // After a clean exit this fails harmlessly; after a failed test it stops the child.
        let _ = self.child.kill();
    }
}

/// Reads the pty's output until it ends: into `screen` and `raw` (every byte), and the terminal's answers to the
/// queries in it to `answers` (written to the input by the answer thread).
fn pump(
    mut output: Box<dyn Read + Send>,
    screen: &Mutex<vt100::Parser>,
    raw: &Mutex<Vec<u8>>,
    answers: &std::sync::mpsc::Sender<Vec<u8>>,
    more: MoreAnswers,
) {
    let mut buf = [0u8; 4096];
    while let Ok(n) = output.read(&mut buf) {
        if n == 0 {
            break;
        }
        raw.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(&buf[..n]);
        // The emulator can panic (vt100 0.18 does on a wide character in a one-column grid): see `emulate`.
        let reply = emulate(|| {
            let mut parser = screen.lock().unwrap_or_else(PoisonError::into_inner);
            parser.process(&buf[..n]);
            [more(&buf[..n]), terminal_answers(&buf[..n], parser.screen())].concat()
        });
        if !reply.is_empty() && answers.send(reply).is_err() {
            break;
        }
    }
}

/// Marks of a synchronized update: what the app writes between them is one frame.
const FRAME_BEGINS: &[u8] = b"\x1b[?2026h";
const FRAME_ENDS: &[u8] = b"\x1b[?2026l";

/// The app's output as a terminal shows it: a frame only once it is whole. Read in the pieces the pty happens to give, a
/// screen showed a dialog half painted, and a test that had waited for its first line did not find its last one.
pub(crate) fn whole_frames(output: Box<dyn Read + Send>) -> Box<dyn Read + Send> {
    Box::new(WholeFrames {
        output,
        held: Vec::new(),
        ready: 0,
    })
}

struct WholeFrames {
    output: Box<dyn Read + Send>,
    /// Read and not yet passed on: the first `ready` bytes may go, the rest is of a frame that has not ended.
    held: Vec<u8>,
    ready: usize,
}

/// How much of `bytes` may be passed on: all but a frame that has begun and not ended, or the start of the mark that
/// begins one.
fn whole(bytes: &[u8]) -> usize {
    let last = |mark: &[u8]| bytes.windows(mark.len()).rposition(|w| w == mark);
    match (last(FRAME_BEGINS), last(FRAME_ENDS)) {
        (Some(begun), ended) if ended.is_none_or(|ended| ended < begun) => begun,
        _ => {
            let cut = (1..FRAME_BEGINS.len())
                .rev()
                .find(|&n| bytes.ends_with(&FRAME_BEGINS[..n]))
                .unwrap_or(0);
            bytes.len() - cut
        }
    }
}

impl WholeFrames {
    /// Reads until some bytes may be passed on, or the output is over.
    fn fill(&mut self) -> std::io::Result<()> {
        while self.ready == 0 && self.take_piece()? {}
        Ok(())
    }

    /// Reads one piece (up to 4096 bytes) and says whether there is more to read for: false at the end of the output.
    fn take_piece(&mut self) -> std::io::Result<bool> {
        let mut piece = [0u8; 4096];
        match self.output.read(&mut piece) {
            Ok(n) if n > 0 => {
                self.held.extend_from_slice(&piece[..n]);
                self.ready = whole(&self.held);
                Ok(true)
            }
            // The output is over: what is left goes, ended or not.
            other => {
                if self.held.is_empty() {
                    other.map(|_| ())?;
                    return Ok(false);
                }
                self.ready = self.held.len();
                Ok(true)
            }
        }
    }
}

impl Read for WholeFrames {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.fill()?;
        let n = self.ready.min(buf.len());
        buf[..n].copy_from_slice(&self.held[..n]);
        self.held.drain(..n);
        self.ready -= n;
        Ok(n)
    }
}

#[test]
fn a_frame_is_shown_only_once_it_is_whole() {
    /// Gives one piece per read, as a pty does.
    struct Pieces(std::collections::VecDeque<&'static [u8]>);
    impl Read for Pieces {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let piece = self.0.pop_front().unwrap_or_default();
            buf[..piece.len()].copy_from_slice(piece);
            Ok(piece.len())
        }
    }
    let pieces: [&[u8]; 5] = [
        b"a\x1b[?20",
        b"26hfirst line ",
        b"last line\x1b[?2026",
        b"lb",
        b"\x1b[?2026hcut off",
    ];
    let mut shown = whole_frames(Box::new(Pieces(pieces.into())));
    let mut reads = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = shown.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        reads.push(String::from_utf8_lossy(&buf[..n]).into_owned());
    }
    assert_eq!(
        reads,
        ["a", "\x1b[?2026hfirst line last line\x1b[?2026lb", "\x1b[?2026hcut off"]
    );
}

/// Runs one emulator step on an output chunk: the screen parse and the answers it yields. The emulator can panic (vt100
/// 0.18 does, on a wide character in a one-column grid). The panic still prints, the chunk yields no answers, and the
/// caller keeps draining the output: a reader that stopped would back the app's output up, and the app would then stop
/// reading its input (the chaos storm's "write did not finish").
pub(crate) fn emulate(step: impl FnOnce() -> Vec<u8>) -> Vec<u8> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(step)).unwrap_or_default()
}

/// Writes `bytes` to the pty's input, as a key press or an answer.
fn write_input(input: &Mutex<Box<dyn Write + Send>>, bytes: &[u8]) {
    let mut input = input.lock().unwrap_or_else(PoisonError::into_inner);
    input.write_all(bytes).unwrap();
    input.flush().unwrap();
}

/// How many events a read had, from its line in the input trace: `… burst of 16 events is 14 messages`.
#[cfg(windows)]
fn events_of_a_read(line: &str) -> Option<usize> {
    line.split_once("burst of ")?.1.split_once(" events")?.0.parse().ok()
}

/// What a terminal answers to the queries in `chunk` (the output just parsed into `screen`): the cursor position
/// (`ESC [ 6 n`), and primary device attributes (`ESC [ c`) without the keyboard enhancement protocol. crossterm sends
/// both at startup and waits for the answers, which a real terminal gives at once.
fn terminal_answers(chunk: &[u8], screen: &vt100::Screen) -> Vec<u8> {
    let contains = |needle: &[u8]| chunk.windows(needle.len()).any(|w| w == needle);
    let mut reply = Vec::new();
    if contains(b"\x1b[6n") {
        let (row, col) = screen.cursor_position();
        reply.extend_from_slice(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
    }
    if contains(b"\x1b[c") {
        reply.extend_from_slice(b"\x1b[?62c");
    }
    reply
}

/// What a terminal of some kind answers to an output chunk, besides [`terminal_answers`] and before them.
type MoreAnswers = fn(&[u8]) -> Vec<u8>;

/// Set among a spawn's variables, the terminal has kitty's keyboard protocol, as Ghostty.
pub(crate) const KEY_RELEASES: &str = "SPIDAIR_TEST_KEY_RELEASES";

fn key_release_answers(chunk: &[u8]) -> Vec<u8> {
    if chunk.windows(4).any(|w| w == b"\x1b[?u") {
        b"\x1b[?0u".to_vec()
    } else {
        Vec::new()
    }
}

/// Set among a spawn's variables, the terminal is one that shows pictures (kitty's graphics protocol).
pub(crate) const PICTURES: &str = "SPIDAIR_TEST_PICTURES";

/// What such a terminal answers, besides [`terminal_answers`] and before them (the app reads up to the device attributes):
/// that it takes pictures, and a cell of 10x20 pixels.
fn picture_answers(chunk: &[u8]) -> Vec<u8> {
    let asked = chunk.windows(7).any(|w| w == b"\x1b_Gi=31");
    if asked {
        b"\x1b_Gi=31;OK\x1b\\\x1b[6;20;10t".to_vec()
    } else {
        Vec::new()
    }
}

/// The text of every user message in a request body (plain string or text blocks).
pub(crate) fn user_texts(body: &Value) -> Vec<String> {
    let messages = body["messages"].as_array().map(Vec::as_slice).unwrap_or_default();
    messages
        .iter()
        .filter(|m| m["role"] == "user")
        .flat_map(|m| match &m["content"] {
            Value::String(s) => vec![s.clone()],
            Value::Array(blocks) => blocks
                .iter()
                .filter_map(|b| b["text"].as_str().map(str::to_owned))
                .collect(),
            _ => vec![],
        })
        .collect()
}

/// The mock's requests once there are `count` of them; panics after [`WAIT`].
pub(crate) fn wait_for_requests(mock: &MockAnthropic, count: usize) -> Vec<Value> {
    let deadline = Instant::now() + WAIT;
    loop {
        let requests = mock.requests();
        if requests.len() >= count {
            return requests;
        }
        assert!(
            Instant::now() < deadline,
            "{count} requests not made; {} made",
            requests.len()
        );
        thread::sleep(POLL);
    }
}

#[cfg(unix)]
#[test]
fn startup_shows_the_model_the_cwd_and_the_branch_in_the_footer() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.wait_for(h.cwd.to_str().unwrap());
    term.wait_for(BRANCH);
    term.quit();
}

#[cfg(unix)]
#[test]
fn a_typed_prompt_streams_the_reply_and_reaches_the_mock() {
    let h = Harness::new(vec![Reply::Text("Hi there, the mock answers.".into())]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("hello");
    term.wait_for("Hi there, the mock answers.");
    let requests = wait_for_requests(&h.mock, 1);
    assert_eq!(requests.len(), 1);
    assert!(user_texts(&requests[0]).iter().any(|t| t.contains("hello")));
    assert_eq!(h.mock.exhausted(), 0);
    term.quit();
}

#[cfg(unix)]
#[test]
fn a_read_tool_call_shows_its_card_and_the_final_answer() {
    let h = Harness::new(vec![Reply::ToolUse {
        id: "toolu_read_1".into(),
        name: "read".into(),
        input: json!({"path": "notes.txt"}),
        then_text: "Read it: the answer is 42.".into(),
    }]);
    std::fs::write(h.cwd.join("notes.txt"), "fixture-token-7319\n").unwrap();
    // The workspace brief (on by default) inlines a named file's text into the typed prompt, which the transcript
    // shows; this test checks the read card, so the brief is switched off here (Node: workspace-brief DEFAULTS).
    let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL, "workspaceBrief": {"enabled": false}});
    std::fs::write(h.agent.join("settings.json"), settings.to_string()).unwrap();
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("read notes.txt");
    term.wait_for("notes.txt");
    term.wait_for("Read it: the answer is 42.");
    // Node view-mode hides a read's body unless ctrl+o (extensions/view-mode/modes.ts:433; modes.test.ts:152-156).
    assert!(
        !term.screen().contains("fixture-token-7319"),
        "the read body shows collapsed"
    );
    term.send(CTRL_O);
    term.wait_for("fixture-token-7319");
    let requests = wait_for_requests(&h.mock, 2);
    // The second request carries the tool result: the file content went back to the model.
    assert!(requests[1].to_string().contains("fixture-token-7319"));
    assert_eq!(h.mock.exhausted(), 0);
    term.quit();
}

/// A device write the command guard blocks is put to the operator on screen: the question names the command and the rule,
/// and Deny returns the guard's refusal to the model. Only Deny is driven: nothing may write to a device here.
#[cfg(unix)]
#[test]
fn a_device_write_asks_on_screen_and_deny_returns_the_refusal() {
    let h = Harness::new(vec![Reply::ToolUse {
        id: "toolu_dd_1".into(),
        name: "bash".into(),
        input: json!({"command": "dd if=/dev/zero of=/dev/sda count=1"}),
        then_text: "The write was refused.".into(),
    }]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("restore the card");
    term.wait_for("Allow bash?");
    term.wait_for("dd.device-write");
    assert!(
        term.screen().contains("dd if=/dev/zero of=/dev/sda count=1"),
        "the question shows the command: {}",
        term.screen()
    );
    assert!(term.screen().contains("Allow once"), "{}", term.screen());
    term.send(b"n");
    term.wait_until_gone("Allow bash?");
    term.wait_for("The write was refused.");
    let requests = wait_for_requests(&h.mock, 2);
    let result = requests[1].to_string();
    assert!(
        result.contains("Blocked by the command guard (dd.device-write)"),
        "the model gets the refusal: {result}"
    );
    assert!(!result.contains("Denied by the user"), "{result}");
    assert_eq!(h.mock.exhausted(), 0);
    term.quit();
}

#[cfg(unix)]
#[test]
fn escape_aborts_a_streaming_reply_and_the_text_stops() {
    let text = format!(
        "{}END-MARKER",
        "alpha bravo charlie delta echo foxtrot golf hotel. ".repeat(4)
    );
    let h = Harness::new(vec![Reply::Slow {
        text,
        chunk_delay: Duration::from_millis(50),
    }]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("go");
    term.wait_for("alpha");
    term.send(ESC);
    term.wait_for("esc again to stop the run");
    term.send(ESC);
    term.wait_for("aborted");
    // The last grapheme of the received text is revealed a frame after the label: wait for the screen to settle.
    term.wait_settled(Duration::from_millis(300));
    let before = term.screen();
    thread::sleep(Duration::from_secs(1));
    assert_eq!(term.screen(), before, "the text kept growing after the abort");
    assert!(
        !before.contains("END-MARKER"),
        "the whole reply streamed before the abort"
    );
    assert!(term.child.try_wait().unwrap().is_none(), "the app exited on abort");
    term.quit();
}

// One Esc arms the stop: the run goes on, the hint says the next Esc stops it, and the hint goes after its window.
#[cfg(unix)]
#[test]
fn one_escape_during_a_reply_says_esc_again_to_stop_and_the_hint_reverts() {
    let text = format!(
        "{}END-MARKER",
        "alpha bravo charlie delta echo foxtrot golf hotel. ".repeat(4)
    );
    let h = Harness::new(vec![Reply::Slow {
        text,
        chunk_delay: Duration::from_millis(50),
    }]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("go");
    term.wait_for("alpha");
    term.send(ESC);
    term.wait_for("esc again to stop");
    term.wait_until_gone("esc again to stop");
    assert!(!term.screen().contains("aborted"), "one esc must not stop the run");
    term.wait_for("END-MARKER");
    term.quit();
}

#[cfg(unix)]
#[test]
fn enter_while_a_reply_streams_steers_the_agent() {
    let slow = Reply::Slow {
        text: "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima. ".repeat(3),
        chunk_delay: Duration::from_millis(50),
    };
    let h = Harness::new(vec![slow, Reply::Text("Steered answer.".into())]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("go");
    term.wait_for("alpha");
    term.type_line("steer me");
    // The steer is sent after the streamed reply: the second request carries it.
    let requests = wait_for_requests(&h.mock, 2);
    assert!(user_texts(&requests[1]).iter().any(|t| t.contains("steer me")));
    term.wait_for("Steered answer.");
    term.quit();
}

/// A background command, then a `job wait` on its job, then the text "answered" once a second request follows the
/// wait's result.
fn job_wait_route(body: &Value) -> loop_mock::Reply {
    match loop_mock::tool_results(body).as_slice() {
        [] => loop_mock::Reply::ToolUse {
            name: "bash".to_owned(),
            input: json!({"command": "sleep 20", "background": true}),
        },
        [receipt] => {
            let id: String = receipt[receipt.find("job-").unwrap_or(0)..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect();
            loop_mock::Reply::ToolUse {
                name: "use_tool".to_owned(),
                input: json!({"name": "job", "arguments": {"action": "wait", "id": id, "timeout": 60}}),
            }
        }
        _ => loop_mock::Reply::Text("answered".to_owned()),
    }
}

/// The read tool, asked again until [`LOOP_CALLS`] results have come back; then the text "done".
fn loop_route(body: &Value) -> loop_mock::Reply {
    if loop_mock::tool_results(body).len() < LOOP_CALLS {
        loop_mock::Reply::ToolUse {
            name: "read".to_owned(),
            input: json!({"path": "notes.txt"}),
        }
    } else {
        loop_mock::Reply::Text("done".to_owned())
    }
}

/// A working dir with the file the looping model reads, the same every time.
fn loop_repo(h: &Harness) {
    std::fs::write(h.cwd.join("notes.txt"), "the same note every time\n").unwrap();
}

/// The operator's message during a `job wait` ends the wait at once: the agent answers within a second, and the
/// message reaches the model in the request that follows the wait's result.
#[cfg(unix)]
#[test]
fn an_operator_message_during_a_job_wait_gets_an_answer_within_a_second() {
    let h = Harness::new(vec![]);
    let mock = h.route(job_wait_route);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("start the job and wait for it");
    let deadline = Instant::now() + WAIT;
    while mock.requests().len() < 2 {
        assert!(Instant::now() < deadline, "the job wait was never sent");
        thread::sleep(Duration::from_millis(20));
    }
    let sent = Instant::now();
    term.type_line("hurry");
    term.wait_for("answered");
    assert!(
        sent.elapsed() < Duration::from_secs(1),
        "answered after {:?}",
        sent.elapsed()
    );
    let requests = mock.requests();
    assert!(
        user_texts(&requests[2]).iter().any(|t| t.contains("hurry")),
        "requests: {}",
        requests
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n---\n")
    );
    term.quit();
}

#[cfg(unix)]
#[test]
fn the_loop_guard_refusal_reaches_the_screen_and_the_model() {
    let h = Harness::new(vec![]);
    loop_repo(&h);
    let mock = h.route(loop_route);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("read the note");
    // Loop-guard refuses the fifth or sixth read (see `ext_line`); the notice is on the screen while the run goes on.
    term.wait_for("blocked tool call");
    term.wait_for("done");
    let requests = mock.requests();
    // The refusal is a steer from loop-guard's turn end. The run waits for the turn's events to be handled before it
    // ends, so the steer always joins the next request: one request per response, no extra turn.
    assert_eq!(requests.len(), LOOP_CALLS + 1, "one request per response");
    assert!(
        requests.iter().any(|r| r.to_string().contains(REFUSAL)),
        "the model is sent the refusal"
    );
    term.quit();
}

#[cfg(unix)]
#[test]
fn with_loop_guard_disabled_nothing_is_refused_or_noted() {
    let h = Harness::new(vec![]);
    loop_repo(&h);
    let settings = json!({
        "defaultProvider": "anthropic",
        "defaultModel": MODEL,
        "nativeExtensions": {"disabled": ["loop-guard"]},
    });
    std::fs::write(h.agent.join("settings.json"), settings.to_string()).unwrap();
    let mock = h.route(loop_route);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("read the note");
    term.wait_for("done");
    let requests = mock.requests();
    assert_eq!(requests.len(), LOOP_CALLS + 1, "one request per response");
    assert!(
        !requests.iter().any(|r| r.to_string().contains(REFUSAL)),
        "no refusal is sent when loop-guard is disabled"
    );
    assert!(!term.screen().contains("blocked tool call"), "{}", term.screen());
    term.quit();
}

#[cfg(unix)]
#[test]
fn a_system_prompt_edit_between_two_prompts_warns_that_the_cache_will_be_busted() {
    // Plan mode is a section of the system prompt, so Shift+Tab between two prompts edits it: the second request
    // reprocesses the cached prefix, and cache-control's warning shows as a warning notice before the reply.
    let h = Harness::new(vec![
        Reply::Text("first answer".into()),
        Reply::Text("second answer".into()),
    ]);
    // A long appended system prompt: the reprocessed part must exceed the tolerance of 1024 tokens to be a bust.
    let appended = format!("Test note: {}", "keep the cache warm. ".repeat(300));
    let mut term = h.spawn(&["--append-system-prompt", &appended]);
    term.wait_for(MODEL);
    term.type_line("hello");
    term.wait_for("first answer");
    term.type_line("/plan");
    term.wait_for("Plan mode on");
    // Deliberate: the system prompt is edited by the plan mode switch, and the test asserts the warning it causes.
    h.mock.expect_bust("system prompt edit (plan mode)");
    term.type_line("again");
    term.wait_for("Warning: Prompt cache will be busted: system prompt changed (first difference at char");
    term.wait_for("second answer");
    assert_eq!(h.mock.exhausted(), 0);
    term.quit();
}

#[cfg(unix)]
#[test]
fn cache_control_warn_false_in_the_user_settings_shows_no_warning() {
    let h = Harness::new(vec![
        Reply::Text("first answer".into()),
        Reply::Text("second answer".into()),
    ]);
    // The user settings of the test home (HOME is the temp home): the same edit as the test above, without the notice.
    let settings = h.root.path().join("home").join(".config").join("spidair");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(
        settings.join("user-settings.json"),
        json!({"cache-control": {"warn": false}}).to_string(),
    )
    .unwrap();
    let appended = format!("Test note: {}", "keep the cache warm. ".repeat(300));
    let mut term = h.spawn(&["--append-system-prompt", &appended]);
    term.wait_for(MODEL);
    term.type_line("hello");
    term.wait_for("first answer");
    term.type_line("/plan");
    term.wait_for("Plan mode on");
    // Deliberate: the system prompt is edited by the plan mode switch; the test asserts that no warning is shown.
    h.mock.expect_bust("system prompt edit (plan mode), warn off");
    term.type_line("again");
    term.wait_for("second answer");
    assert!(
        !term.screen().contains("Prompt cache will be busted"),
        "{}",
        term.screen()
    );
    term.quit();
}

#[cfg(unix)]
#[test]
fn ctrl_c_twice_quits_with_status_zero() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.quit();
}

#[cfg(unix)]
#[test]
fn continue_shows_the_earlier_conversation_and_sends_it_to_the_model() {
    let h = Harness::new(vec![
        Reply::Text("Hi there from the first run.".into()),
        Reply::Text("Second answer.".into()),
    ]);
    let mut first = h.spawn(&[]);
    first.wait_for(MODEL);
    first.type_line("hello");
    first.wait_for("Hi there from the first run.");
    first.quit();

    let mut second = h.spawn(&["-c"]);
    second.wait_for("Hi there from the first run.");
    second.wait_for("hello");
    second.type_line("again");
    second.wait_for("Second answer.");
    let requests = wait_for_requests(&h.mock, 2);
    let body = requests[1].to_string();
    assert!(user_texts(&requests[1]).iter().any(|t| t.contains("hello")));
    assert!(
        body.contains("Hi there from the first run."),
        "the earlier reply was not sent"
    );
    second.quit();
}

/// The prompt that loads the dormant `subagent` bundle (`spidair-lazy`'s trigger phrases): its own request then
/// declares the tool, so the mock can call it in the same turn.
const DELEGATE: &str = "delegate this to a subagent";

/// The screen with every run of whitespace (the wraps of a long tool result) collapsed to one space, so a test can
/// look for a phrase the terminal broke across two lines.
fn flat(term: &Term) -> String {
    term.screen().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The `subagent` tool's refusal of a model that is not marked `[sub]`. The marked list it carries is asserted on its
/// own.
const NO_SUBAGENT: &str = "is not marked [sub], so it cannot run a subagent";

#[cfg(unix)]
#[test]
fn a_refused_model_cannot_spawn_a_subagent_and_the_screen_says_which_models_can() {
    // The model of this fixture is a catalog one, so it calls a dormant tool through `use_tool` (the bundle is loaded
    // by the typed prompt). The subagent tool runs either way: the dispatcher runs the same `Tool` the engine
    // declares, with the same `ToolContext`.
    let h = Harness::new(vec![Reply::ToolUse {
        id: "toolu_sub_1".into(),
        name: "use_tool".into(),
        input: json!({"name": "subagent", "arguments": {
            "task": "say hi", "thinking": "off", "model": format!("anthropic/{REFUSED}")}}),
        then_text: "the subagent was refused".into(),
    }]);
    h.refuse_one_model();
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line(DELEGATE);
    // The schema names no model, so the call reaches the tool, which refuses an unmarked model and names the marked ones:
    // the model answers after the refusal, and the screen shows it.
    term.wait_for("the subagent was refused");
    let screen = flat(&term);
    assert!(
        screen.contains(&format!("model anthropic/{REFUSED} {NO_SUBAGENT}")),
        "the screen names the refused model: {screen}"
    );
    assert!(
        screen.contains("marked: anthropic/"),
        "the screen names the marked models (the line is cut at the pane's width): {screen}"
    );
    // No child was started: the mock saw the parent's two turns only (a child would send its own request).
    let requests = h.mock.requests();
    assert_eq!(
        requests.len(),
        2,
        "two requests: the call and the answer to its refusal"
    );
    assert!(
        requests[1].to_string().contains(NO_SUBAGENT),
        "the model is sent the refusal"
    );
    // And the host reports no run: the runs directory of the agent dir holds no run at all.
    assert_eq!(h.runs(), Vec::<String>::new(), "no child run exists");
    term.quit();
}

#[cfg(unix)]
#[test]
fn a_capable_model_spawns_exactly_one_child_run() {
    // The parent asks for the child; its receipt ends its turn; the child's report comes back as a job result, and the
    // parent answers that. The child's own requests are the ones that do not declare `use_tool` (the parent's do).
    let h = Harness::new(vec![]);
    let route = |body: &Value| {
        // The child's own request carries its task; the parent's carries its prompt (both may offer `use_tool`).
        let child = user_texts(body).iter().any(|t| t.contains("say hi"));
        let sent = body.to_string();
        if child {
            loop_mock::Reply::Text("child reports in".into())
        } else if sent.contains("child reports in") {
            loop_mock::Reply::Text("the parent is done".into())
        } else if sent.contains("Started run") {
            loop_mock::Reply::Text("the parent waits for the child".into())
        } else {
            loop_mock::Reply::ToolUse {
                name: "use_tool".into(),
                input: json!({"name": "subagent", "arguments": {
                    "task": "say hi", "thinking": "off", "model": format!("anthropic/{MODEL}")}}),
            }
        }
    };
    let mock = h.route(route);
    h.refuse_one_model_at(&mock.base_url());
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line(DELEGATE);
    // The parent's answer comes once the child's report is its job result, so the child has finished.
    term.wait_for("the parent is done");
    // One run, started by the call: its output file holds the child's report.
    let runs = h.runs();
    assert_eq!(runs.len(), 1, "one child run: {runs:?}");
    let dir = h.agent.join("subagents/runs").join(&runs[0]);
    let output = std::fs::read_to_string(dir.join("output.md")).unwrap_or_else(|e| panic!("{e}\n{}", flat(&term)));
    assert!(output.contains("child reports in"), "{output}");
    // The child spoke to the mock itself, on the model the call named: its request carries the task.
    let requests = mock.requests();
    let children = requests
        .iter()
        .filter(|b| user_texts(b).iter().any(|t| t.contains("say hi")))
        .count();
    assert_eq!(
        children, 1,
        "the child's own request is the only one that carries its task"
    );
    term.quit();
}

/// What the parent of a lead run asks for: the bundle trigger, then the task. The lead must name its model (the run's
/// `model:` in front matter is not in this fixture), so the refusal is the one `models.json` states.
const LEAD_TASK: &str = "delegate this: spawn a subagent worker on the refused model";

/// The lead fixture: no `tools:` (the child declares everything, as a depth-1 run does) and no `model:` (the call
/// names it).
const LEAD_MD: &str = "---\nname: spidair-lead\ndescription: Leads one area\n---\nYou lead one area.\n";

/// A run with children (a lead) goes through the same check as the top level: its own `subagent` call is refused, the
/// refusal reaches it as the tool result, and no grandchild run is started.
///
/// The parent runs with `subagents.mode: lead` (flat mode stops at depth 1, so a lead would have no `subagent` tool),
/// and the mock routes on the request: the parent (dispatcher mode, `use_tool` declared) asks for the lead; the lead
/// (a depth-1 rpc child, every tool declared) calls `subagent` on the refused model and then answers with the
/// refusal in hand.
#[cfg(unix)]
#[test]
fn a_lead_in_a_child_run_is_refused_the_same_way_and_starts_no_grandchild() {
    let h = Harness::new(vec![]);
    let route = |body: &Value| {
        let declares = |name: &str| {
            body["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|t| t["name"] == name))
        };
        let sent = body.to_string();
        if declares("use_tool") {
            // The parent: it asks for a lead, once; the lead's report (a job result) is its answer. Its receipt ends its
            // turn: the job is the only report it waits for.
            if sent.contains("the lead did not start a worker") {
                loop_mock::Reply::Text("the parent is done".into())
            } else if sent.contains("Started run") {
                loop_mock::Reply::Text("the parent waits for the lead".into())
            } else {
                loop_mock::Reply::ToolUse {
                    name: "use_tool".into(),
                    input: json!({"name": "subagent", "arguments": {
                        "agent": "spidair-lead", "task": LEAD_TASK, "thinking": "off", "model": format!("anthropic/{MODEL}")}}),
                }
            }
        } else if sent.contains(NO_SUBAGENT) {
            // The lead's second turn: the refusal came back as the tool's result.
            loop_mock::Reply::Text("the lead did not start a worker".into())
        } else {
            loop_mock::Reply::ToolUse {
                name: "subagent".into(),
                input: json!({"task": "work", "thinking": "off", "model": format!("anthropic/{REFUSED}")}),
            }
        }
    };
    let mock = h.route(route);
    h.refuse_one_model_at(&mock.base_url());
    std::fs::create_dir_all(h.agent.join("agents")).unwrap();
    std::fs::write(h.agent.join("agents/spidair-lead.md"), LEAD_MD).unwrap();
    let config = h.settings_file(&json!({"mode": "lead"}));
    let mut term = h.spawn_with(&[], &[("SPIDAIR_CONFIG", config.to_str().unwrap())]);
    term.wait_for(MODEL);
    term.type_line(DELEGATE);
    term.wait_for("the parent is done");
    // One run: the lead. The worker it tried to start would be a second one, under the same agent dir.
    let runs = h.runs();
    assert_eq!(runs.len(), 1, "the lead run only, no grandchild: {runs:?}");
    let dir = h.agent.join("subagents/runs").join(&runs[0]);
    // The refusal reached the caller: it is in the lead's own events (its tool result), naming the model and the ones
    // that would have worked.
    let events = Harness::events(&dir);
    assert!(
        events.contains(&format!("model anthropic/{REFUSED} {NO_SUBAGENT}")) && events.contains("marked: anthropic/"),
        "the refusal is the lead's tool result: {events}"
    );
    // The child declared every tool (no lazy registry at depth >= 1), so its call needed no dispatcher — the same tool
    // the top level refused with ran here.
    let requests = mock.requests();
    let declares = |request: &Value, name: &str| {
        request["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|t| t["name"] == name))
    };
    // The parent is in dispatcher mode (it declares `use_tool`, not `subagent`); the lead declares `subagent`.
    let parent = requests
        .iter()
        .find(|r| declares(r, "use_tool"))
        .expect("the parent's request");
    let lead = requests
        .iter()
        .find(|r| !declares(r, "use_tool"))
        .expect("the lead's request");
    assert!(
        !declares(parent, "subagent") && declares(lead, "subagent"),
        "the parent is the dispatcher-mode one, the lead the eager one"
    );
    assert!(
        requests
            .iter()
            .any(|r| !declares(r, "use_tool") && r.to_string().contains(NO_SUBAGENT)),
        "the lead is sent the refusal"
    );
    term.quit();
}

#[cfg(unix)]
#[test]
fn an_unnamed_call_is_refused_because_a_spawn_names_its_model() {
    // The call names no `model:`: a spawn names its model and its thinking level, so nothing starts, and the refusal
    // tells the model which models are marked. The agent's and the session's model decide nothing for a call.
    let h = Harness::new(vec![Reply::ToolUse {
        id: "toolu_sub_1".into(),
        name: "use_tool".into(),
        input: json!({"name": "subagent", "arguments": {"task": "say hi"}}),
        then_text: "no subagent ran".into(),
    }]);
    h.refuse_one_model();
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line(DELEGATE);
    term.wait_for("no subagent ran");
    let requests = h.mock.requests();
    assert_eq!(
        requests.len(),
        2,
        "the mock is asked once more with the refusal, and no child asked anything"
    );
    let refusal = requests[1].to_string();
    assert!(refusal.contains("model is required for a spawn"), "{refusal}");
    assert_eq!(h.runs(), Vec::<String>::new(), "no child run exists");
    term.quit();
}

#[cfg(unix)]
#[test]
fn an_agents_subagent_models_refuses_a_capable_model_and_names_the_agent() {
    // `subagentModels:` in the front matter narrows what is already capable: the model is fine for subagents in
    // `models.json` and still refused for this agent, and the message says whose list refused it.
    const PICKY: &str = "spidair-picky";
    let h = Harness::new(vec![Reply::ToolUse {
        id: "toolu_sub_1".into(),
        name: "use_tool".into(),
        input: json!({"name": "subagent", "arguments": {
            "agent": PICKY, "task": "say hi", "thinking": "off", "model": format!("anthropic/{REFUSED}")}}),
        then_text: "the picky agent was refused".into(),
    }]);
    // Both models are marked `[sub]` in `models.json` here: the agent's list alone refuses `claude-haiku-4-5`.
    let models = json!({"providers": {"anthropic": {
        "baseUrl": h.mock.base_url(), "apiKey": DUMMY_KEY,
        "models": [{"id": MODEL}, {"id": REFUSED}],
        "modelOverrides": {MODEL: {"subagent": true}, REFUSED: {"subagent": true}}
    }}});
    std::fs::write(h.agent.join("models.json"), models.to_string()).unwrap();
    std::fs::create_dir_all(h.agent.join("agents")).unwrap();
    std::fs::write(
        h.agent.join("agents/spidair-picky.md"),
        format!(
            "---\nname: {PICKY}\ndescription: Only one model\ntools: read\nsubagentModels: anthropic/{MODEL}\n---\nYou are picky.\n"
        ),
    )
    .unwrap();
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line(DELEGATE);
    term.wait_for("the picky agent was refused");
    let screen = flat(&term);
    assert!(
        screen.contains(&format!(
            "model anthropic/{REFUSED} is not in {PICKY}'s subagentModels; it may use: anthropic/{MODEL}"
        )),
        "the refusal names the agent's list: {screen}"
    );
    assert_eq!(h.mock.requests().len(), 2, "no child asked the mock anything");
    assert_eq!(h.runs(), Vec::<String>::new(), "no child run exists");
    term.quit();
}

/// Keys typed while the boot animation plays (the splash, "Starting spidair…") do not crash the UI and land in the
/// editor once the first screen is up.
#[cfg(unix)]
#[test]
fn keys_typed_during_the_boot_animation_land_in_the_editor() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn_with(&[], &[("SPIDAIR_BOOT", "1")]);
    term.wait_for("Starting spidair");
    term.send(b"typed during boot");
    term.wait_for(MODEL);
    term.wait_for("typed during boot");
    term.quit();
}

/// The emulator panics on a wide character drawn in a one-column grid (vt100 0.18.1, after a resize to one column; the
/// chaos storm sends such resizes). The reader must keep draining the output past that: a reader that stopped backs the
/// app's output up, the app then stops reading its input, and the chaos run blames the app for a write that never
/// finished.
#[cfg(unix)]
#[test]
fn pump_keeps_reading_after_the_emulator_panics() {
    let screen = Mutex::new(vt100::Parser::new(
        NonZeroU16::new(12).unwrap(),
        NonZeroU16::new(40).unwrap(),
        0,
    ));
    screen
        .lock()
        .unwrap()
        .set_size(NonZeroU16::new(29).unwrap(), NonZeroU16::new(1).unwrap());
    let raw = Mutex::new(Vec::new());
    let (answers, _answer_rx) = std::sync::mpsc::channel();
    let panicking: &[u8] = "🎟\u{FE0F} ticket".as_bytes();
    let tail: &[u8] = b"output after the panic";
    pump(Box::new(panicking.chain(tail)), &screen, &raw, &answers, |_| Vec::new());
    assert!(
        raw.lock().unwrap().ends_with(tail),
        "the reader stopped at the emulator's panic"
    );
}
