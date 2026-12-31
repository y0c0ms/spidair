//! Starts and stops the browser that the browser view shows, and makes sure its `BrowserMCP` daemon runs.
//!
//! The browser runs headless (no window) with the unpacked extension and a dedicated profile under
//! `~/.config/spidair/agent/browser-agent/`; it never uses the operator's profile. spidair owns the processes it starts:
//! `open` starts them when they are not running, `close` and the drop of the host stop the ones it started. It never kills
//! a process it did not start, never matches by name, and never starts a second Chromium on a profile in use. The engine's
//! exit and a restart end them with [`stop_started`].
//!
//! Each started process leads its own process group (`process_group(0)`, so its pid is the group id). Chromium forks
//! helpers (renderers, GPU) that outlive a SIGKILL to the main pid, so a stop also SIGKILLs that group, after the main
//! process is killed and waited for. Only the group recorded at spawn is ever signalled. On Windows there are no
//! process groups: each started process is assigned to a Job Object (spidair-proctree), and a stop ends the tree with
//! it, which reaches a descendant of an exited leader, which `taskkill /T` alone cannot.
//!
//! Spawning and the port check are injected ([`Spawner`], [`PortProbe`]), so tests start nothing.

use std::fs::{self, OpenOptions};
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::net::{SocketAddr, TcpStream};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

#[cfg(unix)]
use nix::sys::signal::{Signal, killpg};
#[cfg(unix)]
use nix::unistd::Pid;
use spidair_browser_view::{DaemonInfo, ViewClient, ViewEvent, read_daemon_info};
use spidair_proctree::ProcessTree;

use crate::browser_desk::DeskHost;
use crate::browser_lookup::{self, Lookup};
use crate::panel_host;

/// How long `open` waits for the daemon file and its port.
const DAEMON_WAIT: Duration = Duration::from_secs(15);
/// How long a stopped child gets to exit before spidair stops waiting for it.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// The pause between two polls of a child or of the daemon file.
const POLL: Duration = Duration::from_millis(50);
/// The connect timeout of the port check (localhost: a live daemon answers at once).
const PROBE_TIMEOUT: Duration = Duration::from_millis(300);
/// How long the protocol check waits for the view's `hello` (connect and first message) before it gives up.
const HELLO_WAIT: Duration = Duration::from_secs(2);
/// The session protocol this host speaks: 2 adds input and navigation. A daemon whose `hello` says less is stale.
pub(crate) const SESSION_PROTOCOL: u32 = 2;
/// The file in the profile that names the extension's worker script last started on it (see [`drop_old_worker`]).
const WORKER_MARKER: &str = "spidair-extension-worker";

/// The Chromium flags, one list. Headless, no window, no debugging port (never `--remote-debugging-port`). The user-data
/// dir, the extension and `about:blank` are added by [`chromium_args`].
const CHROMIUM_FLAGS: &[&str] = &[
    "--headless=new",
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-backgrounding-occluded-windows",
    "--disable-renderer-backgrounding",
    "--disable-background-timer-throttling",
    "--window-size=1280,800",
];

/// The arguments of the Chromium spidair starts on `profile`, with the unpacked `extension`.
pub(crate) fn chromium_args(profile: &Path, extension: &Path) -> Vec<String> {
    let mut args: Vec<String> = CHROMIUM_FLAGS.iter().map(|flag| (*flag).to_owned()).collect();
    args.push(format!("--user-data-dir={}", profile.display()));
    args.push(format!("--load-extension={}", extension.display()));
    args.push("about:blank".to_owned());
    args
}

/// Where the paths and the wait come from. Built by [`HostConfig::from_env`] or by tests.
#[derive(Debug, Clone)]
pub(crate) struct HostConfig {
    /// Set when the browser cannot start (see [`browser_lookup::lookup`]): `open` refuses with this text and starts nothing.
    pub(crate) setup_error: Option<String>,
    pub(crate) chromium: PathBuf,
    pub(crate) extension: PathBuf,
    pub(crate) profile: PathBuf,
    /// `chromium.log`: the stdout and stderr of Chromium are appended here.
    pub(crate) log: PathBuf,
    pub(crate) node: PathBuf,
    pub(crate) daemon_entry: PathBuf,
    /// `~/.browsermcp/daemon.json`.
    pub(crate) daemon_file: PathBuf,
    pub(crate) daemon_wait: Duration,
}

impl HostConfig {
    /// The configuration under the home directory `home`: the paths from [`browser_lookup::lookup`] on the real
    /// environment, filesystem and PATH.
    pub(crate) fn from_env(home: &Path) -> Self {
        let env = |key: &str| std::env::var_os(key);
        let exists = |path: &Path| path.exists();
        let found = browser_lookup::lookup(&Lookup {
            windows: cfg!(windows),
            env: &env,
            home,
            path_dirs: spidair_types::path_dirs(),
            exists: &exists,
        });
        let agent = home.join(".config/spidair/agent/browser-agent");
        Self {
            setup_error: (!found.problems.is_empty()).then(|| found.problems.join(" ")),
            chromium: found.chromium,
            extension: found.extension,
            profile: agent.join("profile"),
            log: agent.join("chromium.log"),
            node: found.node,
            daemon_entry: found.daemon_entry,
            daemon_file: panel_host::daemon_file(home),
            daemon_wait: DAEMON_WAIT,
        }
    }
}

/// Where a child's stdout and stderr go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Output {
    /// Appended to this file.
    Log(PathBuf),
    /// Thrown away.
    Null,
}

/// A process spidair started. Killing it (and its process tree) is the only action spidair takes on it: the process
/// group on unix, the Job Object tree on Windows.
pub(crate) trait Process: Send + Sync {
    /// Whether the process has exited (it is reaped then).
    fn has_exited(&mut self) -> bool;
    /// Asks the process to end by itself (Chromium then saves its tabs and cookies). False where that is
    /// not possible.
    fn ask_to_end(&mut self) -> bool {
        false
    }
    /// Sends the kill signal; the caller waits for the exit with [`has_exited`](Self::has_exited).
    fn force_kill(&mut self);
    /// SIGKILL to the process group the process led at spawn (its helpers). Called after the main process is stopped.
    /// On Windows, the tree (a Job Object) is ended instead, reaching descendants of an exited leader.
    fn kill_group(&mut self);
}

/// Starts processes.
pub(crate) trait Spawner: Send + Sync {
    fn spawn(&self, program: &Path, args: &[String], output: Output) -> io::Result<Box<dyn Process>>;
}

/// Whether something accepts TCP connections on 127.0.0.1 at `port`, and what the view's `hello` of that daemon says.
pub(crate) trait PortProbe: Send + Sync {
    fn accepts(&self, port: u16) -> bool;

    /// The `protocol` of the view's `hello` from the daemon on `port`, or `None` when no readable `hello` arrives.
    fn hello_protocol<'a>(
        &'a self,
        port: u16,
        token: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<u32>> + Send + 'a>>;
}

/// The real spawner: `std::process::Command`, with the stdin closed.
pub(crate) struct OsSpawner;

impl Spawner for OsSpawner {
    fn spawn(&self, program: &Path, args: &[String], output: Output) -> io::Result<Box<dyn Process>> {
        let mut command = Command::new(program);
        command.args(args).stdin(Stdio::null());
        #[cfg(unix)]
        command.process_group(0);
        match output {
            Output::Null => {
                command.stdout(Stdio::null()).stderr(Stdio::null());
            }
            Output::Log(path) => {
                let mut options = OpenOptions::new();
                options.create(true).append(true);
                #[cfg(unix)]
                options.mode(0o600);
                let file = options.open(path)?;
                command.stdout(file.try_clone()?).stderr(file);
            }
        }
        let child = command.spawn()?;
        // The tree is built immediately after the spawn (no await in between), before the child can start a grandchild.
        let pid = child.id();
        let tree = ProcessTree::assign(Some(pid));
        // Also when spidair is killed or its terminal is closed, nothing it started stays behind.
        #[cfg(unix)]
        let watch = spidair_desk::Watch::over(pid, 0).ok();
        // The child leads its own group (see `process_group(0)` above), so its pid is the group id.
        #[cfg(unix)]
        let group = i32::try_from(pid).ok();
        let child = Arc::new(Mutex::new(ChildProcess {
            child,
            #[cfg(unix)]
            group,
            #[cfg(unix)]
            _watch: watch,
            tree,
        }));
        started().push(Arc::downgrade(&child));
        Ok(Box::new(child))
    }
}

/// The processes [`OsSpawner`] started. A host drops the one it stops, whose entry then leads nowhere.
static STARTED: Mutex<Vec<Weak<Mutex<ChildProcess>>>> = Mutex::new(Vec::new());

fn started() -> MutexGuard<'static, Vec<Weak<Mutex<ChildProcess>>>> {
    STARTED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Stops the browser and the daemon this process started and still has, and waits for their end (up to [`STOP_WAIT`] each).
/// The engine calls it as it exits and before another build takes its place. Neither can be left to the drop of the host: the
/// agent holds its tools, a tool holds the agent, and an `exec` drops nothing. A host that is just starting them does not hold
/// this up.
pub(crate) fn stop_started() {
    let all = std::mem::take(&mut *started());
    for child in all.iter().filter_map(Weak::upgrade) {
        kill_blocking(Box::new(child));
    }
    // After the browser on it.
    crate::browser_desk::end_started();
}

impl Process for Arc<Mutex<ChildProcess>> {
    fn has_exited(&mut self) -> bool {
        self.lock().unwrap_or_else(PoisonError::into_inner).has_exited()
    }

    fn ask_to_end(&mut self) -> bool {
        self.lock().unwrap_or_else(PoisonError::into_inner).ask_to_end()
    }

    fn force_kill(&mut self) {
        self.lock().unwrap_or_else(PoisonError::into_inner).force_kill();
    }

    fn kill_group(&mut self) {
        self.lock().unwrap_or_else(PoisonError::into_inner).kill_group();
    }
}

/// A real child process and the process group it leads.
struct ChildProcess {
    child: Child,
    /// The group the child leads (`None` only if its pid does not fit a `pid_t`). Only read on unix (`killpg`); on
    /// Windows the tree is the only end of the tree.
    #[cfg(unix)]
    group: Option<i32>,
    #[cfg(unix)]
    _watch: Option<spidair_desk::Watch>,
    /// The child's process tree. On Windows a live Job Object: dropping the child clears `KILL_ON_JOB_CLOSE`, so what
    /// it started keeps running. On unix a no-op.
    tree: ProcessTree,
}

impl Process for ChildProcess {
    fn has_exited(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    #[cfg(unix)]
    fn ask_to_end(&mut self) -> bool {
        self.group
            .is_some_and(|pid| nix::sys::signal::kill(Pid::from_raw(pid), Signal::SIGTERM).is_ok())
    }

    fn force_kill(&mut self) {
        // The child is ours (spawned by `OsSpawner`); a failed kill means it already went away.
        let _ = self.child.kill();
    }

    /// Pid reuse: the group id is the leader's pid, and the kernel does not hand out a pid that is still the id of a
    /// live group, so while any helper of the group lives the id is safe to signal. Once the group is empty the id can
    /// be reused by an unrelated process that leads a group, and `killpg` could then hit it. The window is the time
    /// between the last helper's exit and this call (immediately after the main process is stopped), which is why the
    /// group is killed right away and never later.
    fn kill_group(&mut self) {
        // ESRCH: the group is already empty. Nothing else is signalled.
        #[cfg(unix)]
        if let Some(group) = self.group {
            let _ = killpg(Pid::from_raw(group), Signal::SIGKILL);
        }
        // Windows has no process groups to signal: the tree (a Job Object) ends the child and everything it started,
        // including a grandchild whose parent already exited, which `taskkill /T` alone cannot.
        #[cfg(windows)]
        self.tree.kill();
    }
}

impl Drop for ChildProcess {
    /// The child is dropped without `kill_group`: what it started keeps running, exactly as dropping a std `Child`
    /// does on unix.
    fn drop(&mut self) {
        self.tree.release();
    }
}

/// The real port check: a TCP connect to 127.0.0.1.
pub(crate) struct TcpProbe;

impl PortProbe for TcpProbe {
    fn accepts(&self, port: u16) -> bool {
        TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), PROBE_TIMEOUT).is_ok()
    }

    fn hello_protocol<'a>(
        &'a self,
        port: u16,
        token: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<u32>> + Send + 'a>> {
        Box::pin(async move {
            let url = format!("ws://127.0.0.1:{port}/view");
            let read = async {
                let mut client = ViewClient::connect(&url, token).await.ok()?;
                match client.next_event().await {
                    Ok(Some(ViewEvent::Hello { protocol, .. })) => Some(protocol),
                    _ => None,
                }
            };
            tokio::time::timeout(HELLO_WAIT, read).await.ok().flatten()
        })
    }
}

/// What `open` does with the daemon that answers (or does not) on the port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Nothing answers: start the daemon.
    Start,
    /// A current daemon (protocol 2 or more) answers: connect to it.
    Reuse,
    /// An old daemon answers and spidair started it: stop it, then start the current one.
    Replace,
    /// A stale daemon answers and spidair did not start it: leave it running and say so.
    Refuse,
}

/// The stale-daemon rule. `answering`: whether a daemon answers at the daemon file's port; `protocol`: the protocol of
/// its view `hello` (`None`: no readable hello within the wait). A daemon whose protocol is below [`SESSION_PROTOCOL`] is
/// old. spidair replaces only the daemon it started itself (`owned`: alive and started by this host). Its own daemon
/// that says no hello is busy, not old: it is kept, since killing it would end the calls on it and the next one comes
/// from the same files. Any other daemon that is old or says no hello is refused, never killed. When nothing answers,
/// the daemon is started.
pub(crate) fn verdict(answering: bool, protocol: Option<u32>, owned: bool) -> Verdict {
    match (answering, protocol) {
        (false, _) => Verdict::Start,
        (true, Some(protocol)) if protocol >= SESSION_PROTOCOL => Verdict::Reuse,
        (true, None) if owned => Verdict::Reuse,
        (true, _) if owned => Verdict::Replace,
        (true, _) => Verdict::Refuse,
    }
}

/// The message for a refused stale daemon: the model and the user both read it, and it says what to do.
pub(crate) fn stale_daemon_message(port: u16, protocol: Option<u32>) -> String {
    let found = found_protocol(protocol);
    format!(
        "The BrowserMCP daemon on port {port} is an older build ({found}; this spidair needs protocol {SESSION_PROTOCOL}, \
         which takes clicks and typing). spidair did not start it, so it does not kill it. Restart the daemon yourself \
         (stop the process listening on port {port}, then open the browser view again)."
    )
}

fn found_protocol(protocol: Option<u32>) -> String {
    match protocol {
        Some(protocol) => format!("protocol {protocol}"),
        None => "no readable view hello".to_owned(),
    }
}

/// The message for a daemon this call started from `entry` that is itself an older build: starting it again would not
/// help, so the user is told to rebuild it.
fn old_build_message(entry: &Path, protocol: Option<u32>) -> String {
    format!(
        "The BrowserMCP daemon at {} is an older build ({}; this spidair needs protocol {SESSION_PROTOCOL}). Rebuild the \
         fork (pnpm build), or set SPIDAIR_BROWSERMCP_ENTRY to a current build.",
        entry.display(),
        found_protocol(protocol)
    )
}

/// What a successful `open` did.
#[derive(Debug)]
pub(crate) struct Opened {
    /// The daemon's view port and token, to connect the feed.
    pub(crate) info: DaemonInfo,
    /// This call started Chromium (false: it was already running, started by spidair earlier).
    pub(crate) chromium_started: bool,
    /// This call started the daemon (false: a running daemon was reused).
    pub(crate) daemon_started: bool,
}

/// Owns the Chromium and daemon processes that spidair started.
pub(crate) struct BrowserHost {
    config: HostConfig,
    spawner: Box<dyn Spawner>,
    probe: Box<dyn PortProbe>,
    chromium: Option<Box<dyn Process>>,
    daemon: Option<Box<dyn Process>>,
    /// The hidden display Chromium runs on when the Browser tab is on; without it Chromium runs headless.
    desk: Option<DeskHost>,
}

impl BrowserHost {
    /// A host with the real spawner and port check.
    pub(crate) fn new(config: HostConfig) -> Self {
        Self::with_deps(config, Box::new(OsSpawner), Box::new(TcpProbe))
    }

    /// A host with the given spawner and port check (tests inject fakes).
    pub(crate) fn with_deps(config: HostConfig, spawner: Box<dyn Spawner>, probe: Box<dyn PortProbe>) -> Self {
        Self {
            config,
            spawner,
            probe,
            chromium: None,
            daemon: None,
            desk: None,
        }
    }

    /// Runs the browser on `desk`, where the Browser tab shows it.
    #[must_use]
    pub(crate) fn on_desk(mut self, desk: DeskHost) -> Self {
        self.desk = Some(desk);
        self
    }

    /// Shows the browser in the Browser tab: its display and Chromium on it, which need nothing of the agent's side. Returns
    /// whether Chromium was started now; `None` when there is no display (the tab then says what is missing, and the agent
    /// gets its browser headless).
    fn show(&mut self) -> Result<Option<bool>, String> {
        let taken = self.chromium.is_none() && profile_in_use(&self.config.profile).is_some();
        let Some(desk) = &mut self.desk else {
            return Ok(None);
        };
        if let Err(why) = desk.ensure(taken) {
            desk.failed(why);
            return Ok(None);
        }
        let runs = self.chromium.as_mut().is_some_and(|child| !child.has_exited());
        // A browser with no window left (the operator closed the last one) gets a new one.
        let start = !(taken || runs && desk.has_window());
        if start {
            let started = self.check_binary().and_then(|()| self.spawn_chromium());
            if let (Err(why), Some(desk)) = (&started, &self.desk) {
                desk.failed(why.clone());
            }
            started?;
        }
        if let Some(desk) = &self.desk {
            desk.show();
        }
        Ok(Some(start))
    }

    /// Makes the browser and the daemon run, and returns the daemon's view port and token. A running daemon is reused;
    /// a running Chromium is kept. When this call fails, what it started is stopped again.
    pub(crate) async fn open(&mut self) -> Result<Opened, String> {
        let shown = self.show()?;
        if let Some(message) = &self.config.setup_error {
            return Err(message.clone());
        }
        if let Some(chromium_started) = shown {
            let (info, daemon_started) = self.ensure_daemon().await?;
            if let (true, Some(desk)) = (chromium_started || daemon_started, &self.desk) {
                desk.follow_agent(info.clone());
            }
            return Ok(Opened {
                info,
                chromium_started,
                daemon_started,
            });
        }
        let chromium_running = self.chromium.as_mut().is_some_and(|child| !child.has_exited());
        if !chromium_running {
            self.chromium = None;
            self.check_chromium()?;
        }
        let (info, daemon_started) = self.ensure_daemon().await?;
        let spawned = if chromium_running {
            Ok(())
        } else {
            self.spawn_chromium()
        };
        if let Err(message) = spawned {
            if daemon_started {
                self.stop_daemon().await;
            }
            return Err(message);
        }
        if let (true, Some(desk)) = (!chromium_running || daemon_started, &self.desk) {
            // The tab cannot show the page, and offers its address.
            desk.follow_agent(info.clone());
        }
        Ok(Opened {
            info,
            chromium_started: !chromium_running,
            daemon_started,
        })
    }

    /// Stops what spidair started: each process is killed, then waited for (up to 2 s). A process that already exited is
    /// left alone.
    pub(crate) async fn stop(&mut self) {
        self.stop_daemon().await;
        if let Some(child) = self.chromium.take() {
            stop_process(child).await;
        }
        if let Some(desk) = &mut self.desk {
            desk.end();
        }
    }

    /// Closes the browser for the operator, as [`Self::stop`]. A browser that another spidair started goes on: it is shown
    /// again and the reason comes back.
    pub(crate) async fn close(&mut self) -> Result<(), String> {
        if self.chromium.is_none() && profile_in_use(&self.config.profile).is_some() {
            if let Some(desk) = &self.desk {
                desk.show();
            }
            return Err("The browser was started by another spidair that still runs: close it there.".to_owned());
        }
        self.stop().await;
        Ok(())
    }

    /// Refuses before anything starts: the Chromium binary and the extension dir must exist, and the profile must not be
    /// in use by a live Chromium.
    fn check_chromium(&self) -> Result<(), String> {
        self.check_binary()?;
        let config = &self.config;
        if !config.extension.is_dir() {
            return Err(format!(
                "The browser extension is not at {}. Build the BrowserMCP fork (pnpm build), or set \
                 SPIDAIR_BROWSER_EXTENSION to the unpacked extension.",
                config.extension.display()
            ));
        }
        if let Some(pid) = profile_in_use(&config.profile) {
            return Err(format!(
                "The browser profile {} is in use by a running Chromium (pid {pid}). Close that browser first; spidair \
                 does not start a second one on the same profile.",
                config.profile.display()
            ));
        }
        Ok(())
    }

    fn check_binary(&self) -> Result<(), String> {
        if self.config.chromium.is_file() {
            return Ok(());
        }
        Err(format!(
            "Chromium is not at {}. Install it there, or set SPIDAIR_CHROMIUM to the binary.",
            self.config.chromium.display()
        ))
    }

    /// Starts Chromium on the dedicated profile with the extension: on the hidden display when it runs, else headless.
    fn spawn_chromium(&mut self) -> Result<(), String> {
        let config = &self.config;
        create_private_dir(&config.profile)?;
        drop_old_worker(&config.profile, &config.extension);
        let on_desk = self
            .desk
            .as_ref()
            .and_then(|desk| desk.launch(&config.chromium, &config.profile, &config.extension));
        let (program, args) = on_desk.unwrap_or_else(|| {
            (
                config.chromium.clone(),
                chromium_args(&config.profile, &config.extension),
            )
        });
        let child = self
            .spawner
            .spawn(&program, &args, Output::Log(config.log.clone()))
            .map_err(|e| format!("Chromium did not start ({}): {e}", config.chromium.display()))?;
        // A Chromium that still runs without a window opens the new one itself, and the process started here ends.
        if self.chromium.as_mut().is_none_or(|child| child.has_exited()) {
            self.chromium = Some(child);
        }
        Ok(())
    }

    /// The daemon: a running one (its daemon file names a port that accepts connections, and its view `hello` is protocol
    /// 2 or more) is reused; a stale one is replaced when spidair started it, and refused otherwise (see [`verdict`]).
    /// Otherwise one is started and waited for. Returns the daemon file's content and whether this call started the daemon.
    async fn ensure_daemon(&mut self) -> Result<(DaemonInfo, bool), String> {
        let mut running = self.daemon.as_mut().is_some_and(|child| !child.has_exited());
        if let Some(info) = self.answering_daemon() {
            let protocol = self.probe.hello_protocol(info.port, &info.token).await;
            match verdict(true, protocol, running) {
                Verdict::Reuse => return Ok((info, false)),
                Verdict::Refuse => return Err(stale_daemon_message(info.port, protocol)),
                Verdict::Replace | Verdict::Start => {
                    self.stop_daemon().await;
                    running = false;
                }
            }
        }
        // An owned daemon that is still alive is starting (or stuck): wait for it instead of starting a second one.
        if !running {
            self.daemon = None;
            self.start_daemon()?;
        }
        if let Some(info) = self.wait_for_daemon().await {
            if !running {
                self.refuse_old_build(info.port, &info.token).await?;
            }
            return Ok((info, !running));
        }
        if !running {
            self.stop_daemon().await;
        }
        let log = self.config.daemon_file.with_file_name("daemon.log");
        Err(format!(
            "The BrowserMCP daemon did not answer within {} s. Check {} (the daemon file must be mode 600) and {}.",
            self.config.daemon_wait.as_secs(),
            self.config.daemon_file.display(),
            log.display()
        ))
    }

    fn start_daemon(&mut self) -> Result<(), String> {
        let config = &self.config;
        if !config.daemon_entry.is_file() {
            return Err(format!(
                "The BrowserMCP daemon is not at {}. Build the fork (pnpm build), or set SPIDAIR_BROWSERMCP_ENTRY.",
                config.daemon_entry.display()
            ));
        }
        let args = [config.daemon_entry.display().to_string()];
        let child = self
            .spawner
            .spawn(&config.node, &args, Output::Null)
            .map_err(|e| format!("The BrowserMCP daemon did not start ({}): {e}", config.node.display()))?;
        self.daemon = Some(child);
        Ok(())
    }

    /// The daemon file's content, when it reads and its port accepts connections.
    fn answering_daemon(&self) -> Option<DaemonInfo> {
        read_daemon_info(&self.config.daemon_file)
            .ok()
            .filter(|info| self.probe.accepts(info.port))
    }

    /// Polls until the daemon file reads and its port accepts connections, up to the configured wait.
    /// For a daemon this call just started from our own files: when it is old too, the next call would only replace it
    /// again, so it is stopped and the user is told to rebuild.
    async fn refuse_old_build(&mut self, port: u16, token: &str) -> Result<(), String> {
        let protocol = self.probe.hello_protocol(port, token).await;
        if verdict(true, protocol, true) == Verdict::Reuse {
            return Ok(());
        }
        self.stop_daemon().await;
        Err(old_build_message(&self.config.daemon_entry, protocol))
    }

    async fn wait_for_daemon(&self) -> Option<DaemonInfo> {
        let deadline = Instant::now() + self.config.daemon_wait;
        loop {
            if let Some(info) = self.answering_daemon() {
                return Some(info);
            }
            if Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    async fn stop_daemon(&mut self) {
        if let Some(child) = self.daemon.take() {
            stop_process(child).await;
        }
    }
}

impl Drop for BrowserHost {
    /// The processes it started are killed, and waited for briefly. An exit does not count on this: see [`stop_started`].
    fn drop(&mut self) {
        for child in [self.chromium.take(), self.daemon.take()].into_iter().flatten() {
            kill_blocking(child);
        }
        if let Some(desk) = &mut self.desk {
            desk.end();
        }
    }
}

/// Kills a process spidair started (unless it already exited), then waits up to [`STOP_WAIT`] for the exit. Then its
/// process group is killed, even when the main process had exited on its own (its helpers may still run).
async fn stop_process(mut child: Box<dyn Process>) {
    for asked in [true, false] {
        if child.has_exited() {
            break;
        }
        if !asked {
            child.force_kill();
        } else if !child.ask_to_end() {
            continue;
        }
        let deadline = Instant::now() + STOP_WAIT;
        while Instant::now() < deadline && !child.has_exited() {
            tokio::time::sleep(POLL).await;
        }
    }
    child.kill_group();
}

/// The blocking form of [`stop_process`], for the drop of the host.
fn kill_blocking(mut child: Box<dyn Process>) {
    for asked in [true, false] {
        if child.has_exited() {
            break;
        }
        if !asked {
            child.force_kill();
        } else if !child.ask_to_end() {
            continue;
        }
        let deadline = Instant::now() + STOP_WAIT;
        while Instant::now() < deadline && !child.has_exited() {
            std::thread::sleep(POLL);
        }
    }
    child.kill_group();
}

/// The pid of the live Chromium that holds `profile`, from its `SingletonLock` (a symlink to `host-pid`), or `None` when
/// no lock is there, or its pid is gone or now belongs to a process that is not a browser on this profile. spidair stops
/// Chromium with SIGKILL, so the lock stays behind and its pid can be reused after a reboot or a pid wrap.
pub(crate) fn profile_in_use(profile: &Path) -> Option<u32> {
    let target = fs::read_link(profile.join("SingletonLock")).ok()?;
    let pid: u32 = target.to_string_lossy().rsplit('-').next()?.parse().ok()?;
    let cmdline = fs::read(Path::new("/proc").join(pid.to_string()).join("cmdline")).ok()?;
    let wanted = format!("--user-data-dir={}", profile.display());
    names_argument(&cmdline, wanted.as_bytes()).then_some(pid)
}

/// Whether `cmdline` holds `wanted` up to the end of an argument. Chromium rewrites its command line into one string
/// with spaces between the arguments, so a space ends an argument as a NUL does.
fn names_argument(cmdline: &[u8], wanted: &[u8]) -> bool {
    cmdline
        .windows(wanted.len())
        .enumerate()
        .any(|(at, found)| found == wanted && matches!(cmdline.get(at + wanted.len()), None | Some(0 | b' ')))
}

/// Creates `dir` (and its missing parents) with mode 0700 when it is missing (off unix: the user profile's own ACL).
fn create_private_dir(dir: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder
        .create(dir)
        .map_err(|e| format!("The browser profile {} could not be created: {e}", dir.display()))
}

/// Makes Chromium run the extension that is there. It keeps a copy of the extension's worker script in the profile and runs
/// that one, also after the files changed and with another version in the manifest (measured with Chromium 156), so a
/// rebuilt fork went on with its old code. When the script is not the one last started on this profile, the copies are
/// removed: `Default/Service Worker`, which Chromium makes anew. The pairing is not in there (`Local Extension Settings`).
/// A failure leaves things as they were, and the next start tries again.
fn drop_old_worker(profile: &Path, extension: &Path) {
    let Ok(script) = fs::read(extension.join("background.js")) else {
        return;
    };
    let mut hasher = DefaultHasher::new();
    script.hash(&mut hasher);
    let now = format!("{:016x}", hasher.finish());
    let marker = profile.join(WORKER_MARKER);
    if fs::read_to_string(&marker).is_ok_and(|last| last == now) {
        return;
    }
    let removed = fs::remove_dir_all(profile.join("Default").join("Service Worker"));
    if removed.is_ok() || removed.is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        fs::write(marker, now).ok();
    }
}

#[cfg(test)]
pub(crate) mod fakes {
    //! Fake spawner and port check for the tests: they record what would start and stop, and start nothing.

    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;

    /// One fake spawn: the program and its arguments.
    pub(crate) type Spawn = (PathBuf, Vec<String>);

    /// Called with the program and arguments of each fake spawn; it may write files or open the fake port.
    pub(crate) type OnSpawn = Arc<dyn Fn(&Path, &[String]) + Send + Sync>;

    /// The fake spawner. Clones share the records.
    #[derive(Clone)]
    pub(crate) struct FakeSpawner {
        /// Each spawn: the program and its arguments.
        pub(crate) spawned: Arc<Mutex<Vec<Spawn>>>,
        /// Each kill: the program killed.
        pub(crate) killed: Arc<Mutex<Vec<PathBuf>>>,
        /// Each process-group kill: the program whose group was killed.
        pub(crate) groups_killed: Arc<Mutex<Vec<PathBuf>>>,
        pub(crate) on_spawn: OnSpawn,
    }

    impl FakeSpawner {
        pub(crate) fn new(on_spawn: OnSpawn) -> Self {
            Self {
                spawned: Arc::default(),
                killed: Arc::default(),
                groups_killed: Arc::default(),
                on_spawn,
            }
        }

        pub(crate) fn groups_killed(&self) -> Vec<PathBuf> {
            self.groups_killed.lock().unwrap_or_else(|e| panic!("{e}")).clone()
        }

        pub(crate) fn spawned_programs(&self) -> Vec<PathBuf> {
            self.spawned
                .lock()
                .unwrap_or_else(|e| panic!("{e}"))
                .iter()
                .map(|(p, _)| p.clone())
                .collect()
        }

        pub(crate) fn killed(&self) -> Vec<PathBuf> {
            self.killed.lock().unwrap_or_else(|e| panic!("{e}")).clone()
        }
    }

    impl Spawner for FakeSpawner {
        fn spawn(&self, program: &Path, args: &[String], _output: Output) -> io::Result<Box<dyn Process>> {
            self.spawned
                .lock()
                .unwrap_or_else(|e| panic!("{e}"))
                .push((program.to_path_buf(), args.to_vec()));
            (self.on_spawn)(program, args);
            Ok(Box::new(FakeProcess {
                program: program.to_path_buf(),
                exited: Arc::new(AtomicBool::new(false)),
                killed: self.killed.clone(),
                groups_killed: self.groups_killed.clone(),
            }))
        }
    }

    /// A fake process: it exits when killed.
    struct FakeProcess {
        program: PathBuf,
        exited: Arc<AtomicBool>,
        killed: Arc<Mutex<Vec<PathBuf>>>,
        groups_killed: Arc<Mutex<Vec<PathBuf>>>,
    }

    impl Process for FakeProcess {
        fn has_exited(&mut self) -> bool {
            self.exited.load(Ordering::SeqCst)
        }

        fn force_kill(&mut self) {
            self.killed
                .lock()
                .unwrap_or_else(|e| panic!("{e}"))
                .push(self.program.clone());
            self.exited.store(true, Ordering::SeqCst);
        }

        fn kill_group(&mut self) {
            self.groups_killed
                .lock()
                .unwrap_or_else(|e| panic!("{e}"))
                .push(self.program.clone());
        }
    }

    /// The fake port check: accepts every port while `open` is set. Its `hello` says `protocol` (a current daemon by
    /// default).
    #[derive(Clone)]
    pub(crate) struct FakeProbe {
        pub(crate) open: Arc<AtomicBool>,
        pub(crate) protocol: Arc<Mutex<Option<u32>>>,
        /// When set, a daemon start (see `daemon_starts` in the tests) makes the hello say the current protocol again.
        pub(crate) current_on_start: Arc<AtomicBool>,
    }

    impl FakeProbe {
        pub(crate) fn new(open: bool) -> Self {
            Self {
                open: Arc::new(AtomicBool::new(open)),
                protocol: Arc::new(Mutex::new(Some(SESSION_PROTOCOL))),
                current_on_start: Arc::new(AtomicBool::new(false)),
            }
        }

        /// The same probe, answering with `protocol` in its `hello` (`None`: no readable hello).
        pub(crate) fn with_protocol(self, protocol: Option<u32>) -> Self {
            self.set_protocol(protocol);
            self
        }

        /// A daemon was started: with `current_on_start` it speaks the current protocol.
        pub(crate) fn started(&self) {
            if self.current_on_start.load(Ordering::SeqCst) {
                self.set_protocol(Some(SESSION_PROTOCOL));
            }
        }

        /// From now on the `hello` says `protocol`, also through the clones of this probe.
        pub(crate) fn set_protocol(&self, protocol: Option<u32>) {
            *self.protocol.lock().unwrap_or_else(PoisonError::into_inner) = protocol;
        }
    }

    impl PortProbe for FakeProbe {
        fn accepts(&self, _port: u16) -> bool {
            self.open.load(Ordering::SeqCst)
        }

        fn hello_protocol<'a>(
            &'a self,
            _port: u16,
            _token: &'a str,
        ) -> Pin<Box<dyn Future<Output = Option<u32>> + Send + 'a>> {
            let protocol = *self.protocol.lock().unwrap_or_else(PoisonError::into_inner);
            Box::pin(async move { protocol })
        }
    }

    /// A live process whose command line names `profile` as its user-data dir, in the shape of the Chromium that holds
    /// it: one string with spaces between the arguments.
    #[cfg(unix)]
    pub(crate) fn browser_on(profile: &Path) -> Child {
        use std::os::unix::process::CommandExt as _;
        let title = format!(
            "chromium --headless --user-data-dir={} --no-first-run",
            profile.display()
        );
        // `; exit 0` keeps the shell from replacing itself with `sleep`, so its own command line stays.
        Command::new("sh")
            .arg0(title)
            .args(["-c", "sleep 30; exit 0"])
            .spawn()
            .unwrap_or_else(|e| panic!("{e}"))
    }

    /// Writes a daemon file naming `port` (mode 0600), as the daemon does when it starts.
    pub(crate) fn write_daemon_file(path: &Path, port: u16) {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        }
        let text = format!(r#"{{"port": {port}, "viewToken": "tok-123"}}"#);
        fs::write(path, text).unwrap_or_else(|e| panic!("{e}"));
        #[cfg(unix)]
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap_or_else(|e| panic!("{e}"));
    }
}

/// A host under `dir`: a fake Chromium binary and extension dir, the daemon file under `dir/.browsermcp`, the profile
/// under `dir`, and a short daemon wait. Used by tests only.
#[cfg(test)]
pub(crate) fn test_config(dir: &Path) -> HostConfig {
    let chromium = dir.join("chromium");
    let extension = dir.join("extension");
    let entry = dir.join("daemon.js");
    fs::write(&chromium, "").unwrap_or_else(|e| panic!("{e}"));
    fs::write(&entry, "").unwrap_or_else(|e| panic!("{e}"));
    fs::create_dir_all(&extension).unwrap_or_else(|e| panic!("{e}"));
    let agent = dir.join("agent");
    HostConfig {
        chromium,
        extension,
        profile: agent.join("profile"),
        log: agent.join("chromium.log"),
        node: dir.join("node"),
        daemon_entry: entry,
        daemon_file: dir.join(".browsermcp").join("daemon.json"),
        daemon_wait: Duration::from_millis(200),
        setup_error: None,
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    #[cfg(unix)]
    use super::fakes::browser_on;
    use super::fakes::{FakeProbe, FakeSpawner, write_daemon_file};
    use super::*;
    #[cfg(unix)]
    use nix::sys::signal::killpg;
    #[cfg(unix)]
    use nix::unistd::Pid;

    /// A pid that no process has (above the kernel's pid limit).
    const DEAD_PID: u32 = 999_999_999;

    /// A spawner that writes the daemon file (and opens the probe) when the daemon starts.
    fn daemon_starts(config: &HostConfig, probe: &FakeProbe) -> FakeSpawner {
        let file = config.daemon_file.clone();
        let open = probe.open.clone();
        let current = probe.clone();
        FakeSpawner::new(Arc::new(move |program, _args| {
            if program.ends_with("node") {
                write_daemon_file(&file, 9010);
                open.store(true, Ordering::SeqCst);
                current.started();
            }
        }))
    }

    #[cfg(unix)]
    fn lock_profile(profile: &Path, target: &str) {
        fs::create_dir_all(profile).unwrap_or_else(|e| panic!("{e}"));
        symlink(target, profile.join("SingletonLock")).unwrap_or_else(|e| panic!("{e}"));
    }

    #[test]
    fn chromium_args_pin_the_flags_and_never_a_debug_port() {
        let args = chromium_args(Path::new("/p/profile"), Path::new("/x/ext"));
        assert_eq!(
            args,
            [
                "--headless=new",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-backgrounding-occluded-windows",
                "--disable-renderer-backgrounding",
                "--disable-background-timer-throttling",
                "--window-size=1280,800",
                "--user-data-dir=/p/profile",
                "--load-extension=/x/ext",
                "about:blank",
            ]
        );
        assert!(args.iter().all(|arg| !arg.contains("remote-debugging")));
    }

    #[cfg(unix)]
    #[test]
    fn a_lock_with_a_dead_pid_is_not_in_use() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let profile = dir.path().join("profile");
        lock_profile(&profile, &format!("host-{DEAD_PID}"));
        assert_eq!(profile_in_use(&profile), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_lock_with_a_live_browser_on_the_profile_is_in_use() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let profile = dir.path().join("profile");
        let mut browser = browser_on(&profile);
        lock_profile(&profile, &format!("host-{}", browser.id()));
        assert_eq!(profile_in_use(&profile), Some(browser.id()));
        browser.kill().ok();
        browser.wait().ok();
    }

    #[test]
    fn the_profile_argument_ends_at_a_space_a_nul_or_the_end() {
        let wanted = b"--user-data-dir=/p";
        for held in [
            &b"chromium --user-data-dir=/p --headless"[..],
            b"chromium\0--user-data-dir=/p\0--headless\0",
            b"chromium --user-data-dir=/p",
        ] {
            assert!(names_argument(held, wanted), "{}", String::from_utf8_lossy(held));
        }
        for other in [
            &b"chromium --user-data-dir=/p2"[..],
            b"chromium --user-data-dir=/p/x",
            b"sleep 30",
            b"",
        ] {
            assert!(!names_argument(other, wanted), "{}", String::from_utf8_lossy(other));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_lock_whose_pid_now_belongs_to_another_process_is_not_in_use() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let profile = dir.path().join("profile");
        // The test process is alive, and is no browser on this profile.
        lock_profile(&profile, &format!("host-{}", std::process::id()));
        assert_eq!(profile_in_use(&profile), None);
        // Nor is a browser on another profile, also one whose folder name starts the same.
        let mut other = browser_on(&dir.path().join("profile-2"));
        fs::remove_file(profile.join("SingletonLock")).unwrap_or_else(|e| panic!("{e}"));
        lock_profile(&profile, &format!("host-{}", other.id()));
        assert_eq!(profile_in_use(&profile), None);
        other.kill().ok();
        other.wait().ok();
    }

    #[test]
    fn no_lock_is_not_in_use() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(profile_in_use(&dir.path().join("profile")), None);
    }

    #[tokio::test]
    async fn a_missing_binary_or_extension_is_refused_before_anything_starts() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        let probe = FakeProbe::new(false);
        let spawner = daemon_starts(&config, &probe);

        let mut no_binary = config.clone();
        no_binary.chromium = dir.path().join("missing-chromium");
        let mut host = BrowserHost::with_deps(no_binary, Box::new(spawner.clone()), Box::new(probe.clone()));
        let message = host.open().await.err().unwrap_or_default();
        assert!(message.contains("Chromium is not at"), "{message}");

        let mut no_extension = config.clone();
        no_extension.extension = dir.path().join("missing-extension");
        let mut host = BrowserHost::with_deps(no_extension, Box::new(spawner.clone()), Box::new(probe.clone()));
        let message = host.open().await.err().unwrap_or_default();
        assert!(message.contains("browser extension is not at"), "{message}");

        assert!(spawner.spawned_programs().is_empty(), "nothing may start");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_profile_in_use_by_a_live_chromium_is_refused() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        let mut browser = browser_on(&config.profile);
        lock_profile(&config.profile, &format!("host-{}", browser.id()));
        let probe = FakeProbe::new(false);
        let spawner = daemon_starts(&config, &probe);
        let mut host = BrowserHost::with_deps(config, Box::new(spawner.clone()), Box::new(probe));
        let message = host.open().await.err().unwrap_or_default();
        assert!(message.contains("in use by a running Chromium"), "{message}");
        assert!(
            spawner.spawned_programs().is_empty(),
            "no second Chromium, and no daemon either"
        );
        browser.kill().ok();
        browser.wait().ok();
    }

    #[tokio::test]
    async fn open_starts_the_daemon_and_chromium_and_stop_kills_only_those() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        let probe = FakeProbe::new(false);
        let spawner = daemon_starts(&config, &probe);
        let mut host = BrowserHost::with_deps(config.clone(), Box::new(spawner.clone()), Box::new(probe));

        let opened = host.open().await.unwrap_or_else(|e| panic!("{e}"));
        assert!(opened.chromium_started && opened.daemon_started);
        assert_eq!(opened.info.port, 9010);
        assert_eq!(
            spawner.spawned_programs(),
            [config.node.clone(), config.chromium.clone()]
        );
        let calls = spawner.spawned.lock().unwrap_or_else(|e| panic!("{e}")).clone();
        assert_eq!(calls[0].1, [config.daemon_entry.display().to_string()]);
        assert_eq!(calls[1].1, chromium_args(&config.profile, &config.extension));
        assert_eq!(spawner.killed(), Vec::<PathBuf>::new());

        host.stop().await;
        assert_eq!(spawner.killed(), [config.node.clone(), config.chromium.clone()]);
        assert_eq!(
            spawner.groups_killed(),
            [config.node.clone(), config.chromium.clone()],
            "each stopped process's group is killed after it"
        );
        host.stop().await;
        assert_eq!(spawner.killed().len(), 2, "a stopped process is not killed twice");
    }

    #[test]
    fn a_changed_extension_drops_the_worker_chromium_kept_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (profile, extension) = (dir.path().join("profile"), dir.path().join("ext"));
        let worker = profile.join("Default/Service Worker/ScriptCache");
        let pairing = profile.join("Default/Local Extension Settings");
        for path in [&worker, &pairing, &extension] {
            fs::create_dir_all(path).unwrap_or_else(|e| panic!("{e}"));
        }
        let script = |text: &str| fs::write(extension.join("background.js"), text).unwrap_or_else(|e| panic!("{e}"));
        script("old");
        drop_old_worker(&profile, &extension);
        assert!(
            !worker.exists(),
            "nothing says which script that worker is from: it goes"
        );
        fs::create_dir_all(&worker).unwrap_or_else(|e| panic!("{e}"));
        drop_old_worker(&profile, &extension);
        assert!(worker.exists(), "the same extension keeps its worker");
        script("new");
        drop_old_worker(&profile, &extension);
        assert!(!worker.exists(), "a rebuilt one does not");
        script("newer");
        drop_old_worker(&profile, &extension);
        fs::create_dir_all(&worker).unwrap_or_else(|e| panic!("{e}"));
        drop_old_worker(&profile, &extension);
        assert!(worker.exists(), "a start without a worker counts too");
        assert!(pairing.exists(), "the pairing stays");
    }

    #[tokio::test]
    async fn a_second_open_keeps_the_running_chromium_and_reuses_the_daemon() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        let probe = FakeProbe::new(false);
        let spawner = daemon_starts(&config, &probe);
        let mut host = BrowserHost::with_deps(config, Box::new(spawner.clone()), Box::new(probe));
        host.open().await.unwrap_or_else(|e| panic!("{e}"));

        let again = host.open().await.unwrap_or_else(|e| panic!("{e}"));
        assert!(!again.chromium_started, "the running Chromium is kept");
        assert!(!again.daemon_started, "the running daemon is reused");
        assert_eq!(spawner.spawned_programs().len(), 2, "nothing starts a second time");
    }

    #[test]
    fn the_stale_daemon_rule_by_protocol_and_ownership() {
        // Nothing answers: start, owned or not.
        for owned in [false, true] {
            assert_eq!(verdict(false, None, owned), Verdict::Start);
        }
        // A current daemon (protocol 2, and newer: 3 is the picker) is reused, owned or not.
        for protocol in [2, 3, 4, u32::MAX] {
            for owned in [false, true] {
                assert_eq!(
                    verdict(true, Some(protocol), owned),
                    Verdict::Reuse,
                    "protocol {protocol}, owned {owned}"
                );
            }
        }
        // An old daemon (protocol 1, or no readable hello): spidair refuses one it did not start. Its own is replaced
        // when it names an old protocol, and kept when it says no hello (busy).
        for protocol in [Some(1), Some(0), None] {
            let own = if protocol.is_some() {
                Verdict::Replace
            } else {
                Verdict::Reuse
            };
            assert_eq!(verdict(true, protocol, true), own, "protocol {protocol:?}, owned");
            assert_eq!(
                verdict(true, protocol, false),
                Verdict::Refuse,
                "protocol {protocol:?}, not owned"
            );
        }
    }

    #[test]
    fn the_refusal_names_the_port_the_protocol_and_the_fix() {
        let message = stale_daemon_message(9010, Some(1));
        assert!(message.contains("port 9010"), "{message}");
        assert!(message.contains("protocol 1"), "{message}");
        assert!(message.contains("older build"), "{message}");
        assert!(message.contains("did not start it"), "{message}");
        assert!(message.contains("Restart the daemon yourself"), "{message}");
        assert!(stale_daemon_message(9010, None).contains("no readable view hello"));
    }

    #[tokio::test]
    async fn a_stale_daemon_spidair_did_not_start_is_refused_and_left_running() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        write_daemon_file(&config.daemon_file, 9012);
        let probe = FakeProbe::new(true).with_protocol(Some(1));
        let spawner = daemon_starts(&config, &probe);
        let mut host = BrowserHost::with_deps(config.clone(), Box::new(spawner.clone()), Box::new(probe));

        let message = host.open().await.err().unwrap_or_default();
        assert!(
            message.contains("older build") && message.contains("port 9012"),
            "{message}"
        );
        assert!(spawner.spawned_programs().is_empty(), "no daemon and no Chromium start");
        assert!(spawner.killed().is_empty(), "the stale daemon is not killed");
        assert_eq!(spawner.groups_killed(), Vec::<PathBuf>::new());
    }

    #[tokio::test]
    async fn a_stale_daemon_spidair_started_is_replaced_and_chromium_is_kept() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        let probe = FakeProbe::new(false);
        let spawner = daemon_starts(&config, &probe);
        let mut host = BrowserHost::with_deps(config.clone(), Box::new(spawner.clone()), Box::new(probe.clone()));
        host.open().await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            spawner.spawned_programs(),
            [config.node.clone(), config.chromium.clone()]
        );

        // The owned daemon now answers with protocol 1 (the fork was rebuilt under it): it is stopped, and the current
        // one is started, which answers with the current protocol again.
        probe.set_protocol(Some(1));
        probe.current_on_start.store(true, Ordering::SeqCst);
        let opened = host.open().await.unwrap_or_else(|e| panic!("{e}"));
        assert!(opened.daemon_started, "the replacement is a new daemon");
        assert!(!opened.chromium_started, "the running Chromium is kept");
        assert_eq!(
            spawner.killed(),
            vec![config.node.clone()],
            "only the stale owned daemon is stopped"
        );
        assert_eq!(spawner.groups_killed(), vec![config.node.clone()]);
        assert_eq!(
            spawner.spawned_programs(),
            [config.node.clone(), config.chromium.clone(), config.node.clone()]
        );
    }

    #[tokio::test]
    async fn a_daemon_spidair_starts_that_is_an_old_build_is_stopped_and_named_on_every_call() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        let probe = FakeProbe::new(false).with_protocol(Some(1));
        let spawner = daemon_starts(&config, &probe);
        let mut host = BrowserHost::with_deps(config.clone(), Box::new(spawner.clone()), Box::new(probe.clone()));
        for call in 1..=2 {
            let message = host.open().await.err().unwrap_or_default();
            assert!(
                message.contains("older build (protocol 1") && message.contains("Rebuild the fork"),
                "call {call}: {message}"
            );
            assert_eq!(
                spawner.killed().len(),
                call,
                "call {call}: the old daemon it started is stopped"
            );
            // The stopped daemon's port no longer answers.
            probe.open.store(false, Ordering::SeqCst);
        }
        assert_eq!(
            spawner.spawned_programs(),
            [config.node.clone(), config.node.clone()],
            "no Chromium starts for an old daemon"
        );
    }

    #[tokio::test]
    async fn an_owned_daemon_that_says_no_hello_is_not_killed_on_the_next_call() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        let probe = FakeProbe::new(false).with_protocol(None);
        let spawner = daemon_starts(&config, &probe);
        let mut host = BrowserHost::with_deps(config.clone(), Box::new(spawner.clone()), Box::new(probe));
        host.open().await.unwrap_or_else(|e| panic!("{e}"));
        let opened = host.open().await.unwrap_or_else(|e| panic!("{e}"));
        assert!(!opened.daemon_started);
        assert!(spawner.killed().is_empty(), "the busy daemon keeps running");
        assert_eq!(
            spawner.spawned_programs(),
            [config.node.clone(), config.chromium.clone()]
        );
    }

    #[tokio::test]
    async fn a_running_daemon_is_reused_when_its_port_answers() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        write_daemon_file(&config.daemon_file, 9011);
        let probe = FakeProbe::new(true);
        let spawner = daemon_starts(&config, &probe);
        let mut host = BrowserHost::with_deps(config.clone(), Box::new(spawner.clone()), Box::new(probe));

        let opened = host.open().await.unwrap_or_else(|e| panic!("{e}"));
        assert!(!opened.daemon_started);
        assert!(opened.chromium_started);
        assert_eq!(opened.info.port, 9011);
        assert_eq!(spawner.spawned_programs(), vec![config.chromium.clone()]);
        host.stop().await;
        assert_eq!(
            spawner.killed(),
            vec![config.chromium.clone()],
            "the reused daemon is not ours to stop"
        );
    }

    #[tokio::test]
    async fn a_daemon_file_whose_port_is_closed_starts_a_daemon() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        write_daemon_file(&config.daemon_file, 9011);
        let probe = FakeProbe::new(false);
        let spawner = daemon_starts(&config, &probe);
        let mut host = BrowserHost::with_deps(config.clone(), Box::new(spawner.clone()), Box::new(probe));
        let opened = host.open().await.unwrap_or_else(|e| panic!("{e}"));
        assert!(opened.daemon_started);
        assert_eq!(spawner.spawned_programs()[0], config.node);
    }

    #[tokio::test]
    async fn a_daemon_that_does_not_answer_is_stopped_and_the_error_is_readable() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        let probe = FakeProbe::new(false);
        // The fake daemon never writes its file: the wait fails.
        let spawner = FakeSpawner::new(Arc::new(|_, _| {}));
        let mut host = BrowserHost::with_deps(config.clone(), Box::new(spawner.clone()), Box::new(probe));
        let message = host.open().await.err().unwrap_or_default();
        assert!(message.contains("did not answer within"), "{message}");
        assert!(message.contains("daemon.log"), "{message}");
        assert_eq!(
            spawner.killed(),
            vec![config.node.clone()],
            "what this call started is stopped"
        );
        assert_eq!(
            spawner.spawned_programs(),
            vec![config.node.clone()],
            "Chromium does not start without a daemon"
        );
    }

    #[tokio::test]
    async fn a_child_that_exited_on_its_own_is_not_killed() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        let probe = FakeProbe::new(false);
        let spawner = daemon_starts(&config, &probe);
        let mut host = BrowserHost::with_deps(config.clone(), Box::new(spawner.clone()), Box::new(probe));
        host.open().await.unwrap_or_else(|e| panic!("{e}"));
        // The fake Chromium exits by itself: its handle reads as exited.
        host.chromium
            .as_mut()
            .unwrap_or_else(|| panic!("a Chromium"))
            .force_kill();
        spawner.killed.lock().unwrap_or_else(|e| panic!("{e}")).clear();
        host.stop().await;
        assert_eq!(
            spawner.killed(),
            vec![config.node.clone()],
            "only the running daemon is killed"
        );
    }

    #[tokio::test]
    async fn stop_and_drop_kill_nothing_when_spidair_started_nothing() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        let probe = FakeProbe::new(true);
        let spawner = daemon_starts(&config, &probe);
        let mut host = BrowserHost::with_deps(config, Box::new(spawner.clone()), Box::new(probe));
        host.stop().await;
        drop(host);
        assert_eq!(spawner.killed(), Vec::<PathBuf>::new());
        assert_eq!(
            spawner.groups_killed(),
            Vec::<PathBuf>::new(),
            "no group of a process not started"
        );
        assert_eq!(spawner.spawned_programs(), Vec::<PathBuf>::new());
    }

    #[tokio::test]
    async fn dropping_the_host_kills_what_it_started() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        let probe = FakeProbe::new(false);
        let spawner = daemon_starts(&config, &probe);
        let mut host = BrowserHost::with_deps(config.clone(), Box::new(spawner.clone()), Box::new(probe));
        host.open().await.unwrap_or_else(|e| panic!("{e}"));
        drop(host);
        assert_eq!(spawner.killed(), [config.chromium.clone(), config.node.clone()]);
        assert_eq!(spawner.groups_killed(), [config.chromium.clone(), config.node.clone()]);
    }

    #[cfg(unix)]
    /// The process-group test's guard: kills the group when the test ends, even when an assertion failed first.
    struct GroupGuard(i32);

    #[cfg(unix)]
    impl Drop for GroupGuard {
        fn drop(&mut self) {
            let _ = killpg(Pid::from_raw(self.0), Signal::SIGKILL);
        }
    }

    #[cfg(unix)]
    /// The live (not zombie) processes whose process group is `group`, read from `/proc/<pid>/stat`. A zombie is
    /// dead and only waits for its reaper, so it does not count.
    fn live_members(group: i32) -> Vec<u32> {
        let mut members = Vec::new();
        let Ok(entries) = fs::read_dir("/proc") else {
            return members;
        };
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
                continue;
            };
            let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            // `pid (comm) state ppid pgrp ...`: comm may hold spaces and parentheses, so parse after the last `)`.
            let Some(rest) = stat.rsplit_once(')').map(|(_, rest)| rest) else {
                continue;
            };
            let mut fields = rest.split_whitespace();
            let state = fields.next().unwrap_or_default();
            let pgrp = fields.nth(1).and_then(|field| field.parse::<i32>().ok());
            if pgrp == Some(group) && state != "Z" {
                members.push(pid);
            }
        }
        members
    }

    #[cfg(unix)]
    /// Polls [`live_members`] until `done` holds, up to `limit`. Returns the last reading.
    async fn poll_members(group: i32, limit: Duration, done: impl Fn(&[u32]) -> bool) -> Vec<u32> {
        let deadline = Instant::now() + limit;
        loop {
            let members = live_members(group);
            if done(&members) || Instant::now() >= deadline {
                return members;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stop_kills_the_whole_process_group_a_real_spawn_started() {
        // The real `OsSpawner` path: `sh` leads its group, forks two sleeps into it, and writes its own pid (= the
        // group id) to a file. Only that group is signalled; nothing is matched by name.
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let pid_file = dir.path().join("pgid");
        let script = format!("echo $$ > {}; sleep 300 & sleep 300", pid_file.display());
        let args = ["-c".to_owned(), script];
        let child = OsSpawner
            .spawn(Path::new("/bin/sh"), &args, Output::Null)
            .unwrap_or_else(|e| panic!("{e}"));
        let group: i32 = read_group_id(&pid_file).await;
        let _guard = GroupGuard(group);
        // Wait until the forked sleeps are in the group, so the test really has helpers to kill.
        let before = poll_members(group, Duration::from_secs(5), |m| m.len() >= 3).await;
        assert!(
            before.len() >= 3,
            "the shell and its two sleeps are in the group: {before:?}"
        );

        stop_process(child).await;

        let after = poll_members(group, Duration::from_secs(5), <[u32]>::is_empty).await;
        assert!(after.is_empty(), "no process of group {group} is left: {after:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_stopped_browser_is_asked_first_so_it_can_save_its_tabs() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (pid_file, saved) = (dir.path().join("pgid"), dir.path().join("saved"));
        let script = format!(
            "trap 'echo tabs > {}; exit' TERM; echo $$ > {}; while :; do sleep 0.05; done",
            saved.display(),
            pid_file.display()
        );
        let child = OsSpawner
            .spawn(Path::new("/bin/sh"), &["-c".to_owned(), script], Output::Null)
            .unwrap_or_else(|e| panic!("{e}"));
        let _guard = GroupGuard(read_group_id(&pid_file).await);
        stop_process(child).await;
        assert_eq!(fs::read_to_string(saved).unwrap_or_default(), "tabs\n");
    }

    /// A process that only ends when it is killed.
    struct Deaf(bool);

    impl Process for Deaf {
        fn has_exited(&mut self) -> bool {
            self.0
        }
        fn force_kill(&mut self) {
            self.0 = true;
        }
        fn kill_group(&mut self) {}
    }

    /// A process that cannot be asked to end is killed without a wait for it to do so.
    #[tokio::test]
    async fn a_process_that_cannot_be_asked_is_killed_at_once() {
        let begun = Instant::now();
        stop_process(Box::new(Deaf(false))).await;
        kill_blocking(Box::new(Deaf(false)));
        assert!(begun.elapsed() < STOP_WAIT, "{:?}", begun.elapsed());
    }

    /// The same at the engine's exit; a browser that does not listen is killed.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_exit_asks_the_browser_first_and_waits_no_longer_than_it_must() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let saved = dir.path().join("saved");
        let save = format!("sleep 0.3; echo tabs > {}; exit", saved.display());
        for (name, trap) in [("listens", save.as_str()), ("deaf", "")] {
            let pid_file = dir.path().join(name);
            let script = format!(
                "trap '{trap}' TERM; echo $$ > {}; while :; do sleep 0.05; done",
                pid_file.display()
            );
            let child = OsSpawner
                .spawn(Path::new("/bin/sh"), &["-c".to_owned(), script], Output::Null)
                .unwrap_or_else(|e| panic!("{e}"));
            let group = read_group_id(&pid_file).await;
            let _guard = GroupGuard(group);
            kill_blocking(child);
            let left = poll_members(group, Duration::from_secs(5), <[u32]>::is_empty).await;
            assert!(left.is_empty(), "{name}: {left:?}");
        }
        assert_eq!(fs::read_to_string(saved).unwrap_or_default(), "tabs\n");
    }

    /// The group id `sh` wrote to `file` (a number), polled for up to 5 s.
    async fn read_group_id(file: &Path) -> i32 {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(pid) = fs::read_to_string(file).ok().and_then(|text| text.trim().parse().ok()) {
                return pid;
            }
            assert!(Instant::now() < deadline, "the shell did not write its pid");
            tokio::time::sleep(POLL).await;
        }
    }
}
