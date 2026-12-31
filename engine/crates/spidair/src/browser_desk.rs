//! The hidden display the Browser tab shows (`panel.browserTab`): its start, the arguments that put Chromium on it as an
//! ordinary browser, and the news it gives the screen.
//!
//! Chromium keeps its profile (`browser-agent/profile`), so the sign-ins and tabs of the earlier starts are there. It runs
//! with the session's own environment but the display: its passwords and cookies stay locked with the desktop's keyring. On
//! Windows it is Chrome or Edge, which the display finds by its process.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use spidair_browser_view::DaemonInfo;
use spidair_desk::{Desk, Error, Wake};
use spidair_tui::app::UiRequest;
use spidair_tui::panel::browser_feed::{BrowserFeed, BrowserRequest};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

/// The display's size until the tab is drawn and gives its own.
const FIRST_SIZE: (u16, u16) = (1000, 900);

/// What starts Chromium on the display: a program and its arguments.
pub(crate) type Launch = (PathBuf, Vec<String>);

/// The Chromium flags of the tab's browser. No debugging port (never `--remote-debugging-port`).
#[cfg(any(not(windows), test))]
const FLAGS: &[&str] = &[
    "--ozone-platform=x11",
    "--no-first-run",
    "--no-default-browser-check",
    "--restore-last-session",
    "--hide-crash-restore-bubble",
    // The agent's extension drives the page with the debugger; the bar that says so would take a row of every page.
    "--silent-debugger-extension-api",
    // A file picker opens in the tab, not on a screen the operator may not sit at.
    "--xdg-portal-required-version=999",
    // The display is never covered by another window, whatever Chromium thinks.
    "--disable-backgrounding-occluded-windows",
    "--window-position=0,0",
];

/// The flags of the tab's browser on Windows. No debugging port here either.
#[cfg(any(windows, test))]
const WINDOWS_FLAGS: &[&str] = &[
    "--no-first-run",
    "--no-default-browser-check",
    "--restore-last-session",
    "--hide-crash-restore-bubble",
    "--silent-debugger-extension-api",
    "--disable-backgrounding-occluded-windows",
];
/// Edge signs a new profile in with the computer's account and starts to sync it. The operator can still sign in to any page.
#[cfg(any(windows, test))]
const EDGE_FLAGS: &[&str] = &["--allow-browser-signin=false", "--disable-sync"];

/// The display this process shows. Its host may never be dropped (see `browser_host::stop_started`).
static STARTED: Mutex<Weak<Desk>> = Mutex::new(Weak::new());

fn started() -> MutexGuard<'static, Weak<Desk>> {
    STARTED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Ends the display this process started, as the engine exits or makes room for another build.
pub(crate) fn end_started() {
    let desk = std::mem::take(&mut *started());
    if let Some(desk) = desk.upgrade() {
        desk.end();
    }
}

/// The hidden display of a [`crate::browser_host::BrowserHost`].
pub(crate) struct DeskHost {
    dir: PathBuf,
    ui: UnboundedSender<UiRequest>,
    desk: Option<Arc<Desk>>,
}

impl DeskHost {
    /// A display with its files in `dir`, shown by the app behind `ui`.
    pub(crate) fn new(dir: PathBuf, ui: UnboundedSender<UiRequest>) -> Self {
        Self { dir, ui, desk: None }
    }

    /// Makes the display run. `taken`: a browser runs on this profile already, so its display is the one to show.
    pub(crate) fn ensure(&mut self, taken: bool) -> Result<(), String> {
        if self.desk.as_ref().is_some_and(|desk| desk.is_alive()) {
            return Ok(());
        }
        let wake = self.wake();
        let desk = if taken {
            Desk::attach(&self.dir, wake)
        } else {
            Desk::start(&self.dir, FIRST_SIZE, wake)
        };
        let desk = Arc::new(desk.map_err(|error| explain(&error))?);
        *started() = Arc::downgrade(&desk);
        self.desk = Some(desk);
        Ok(())
    }

    /// Tells the screen that the display has something new (the display itself waits until the screen looked).
    fn wake(&self) -> Wake {
        let ui = self.ui.clone();
        Arc::new(move || {
            let (reply, _answer) = oneshot::channel();
            let request = BrowserRequest::DeskNews;
            ui.send(UiRequest::Browser { request, reply }).ok();
        })
    }

    /// Shows the display in the Browser tab.
    pub(crate) fn show(&self) {
        if let Some(desk) = &self.desk {
            self.tell(BrowserRequest::Desk(Arc::clone(desk)));
        }
    }

    /// Connects the Browser tab to the agent's side of the browser: what the agent does, and the operator's Stop.
    pub(crate) fn follow_agent(&self, info: DaemonInfo) {
        self.tell(BrowserRequest::Open(BrowserFeed::connect(info)));
    }

    /// Says in the Browser tab why there is no browser.
    pub(crate) fn failed(&self, why: String) {
        self.tell(BrowserRequest::OpenFailed(why));
    }

    fn tell(&self, request: BrowserRequest) {
        let (reply, _answer) = oneshot::channel();
        self.ui.send(UiRequest::Browser { request, reply }).ok();
    }

    /// Whether a browser window is open on it.
    pub(crate) fn has_window(&self) -> bool {
        self.desk.as_ref().is_some_and(|desk| desk.windows().browsers > 0)
    }

    /// The program and arguments that start `chromium` on the display.
    pub(crate) fn launch(&self, chromium: &Path, profile: &Path, extension: &Path) -> Option<Launch> {
        let desk = self.desk.as_ref()?;
        let scale = spidair_tui::panel::side::live_browser::scale_for(spidair_tui::panel::cell::cell_px());
        #[cfg(windows)]
        return Some(launch_on_windows(
            desk.browser_args(),
            chromium,
            profile,
            extension,
            scale,
        ));
        #[cfg(not(windows))]
        Some(launch(&desk.browser_env(), chromium, profile, extension, scale))
    }

    /// The browser runs as this process: its windows are the ones to show. Elsewhere all windows on the display are.
    #[cfg(windows)]
    pub(crate) fn browser_is(&self, pid: Option<u32>) {
        if let (Some(desk), Some(pid)) = (&self.desk, pid) {
            desk.browser_is(pid);
        }
    }

    /// Ends the display.
    pub(crate) fn end(&mut self) {
        if let Some(desk) = self.desk.take() {
            desk.end();
        }
    }
}

/// The program and arguments of the browser on Windows; `place` puts its window on the display.
#[cfg(any(windows, test))]
fn launch_on_windows(place: Vec<String>, browser: &Path, profile: &Path, extension: &Path, scale: f32) -> Launch {
    let owned = |flags: &[&str]| flags.iter().map(|flag| (*flag).to_owned()).collect::<Vec<_>>();
    let mut args = owned(WINDOWS_FLAGS);
    if browser
        .file_stem()
        .is_some_and(|name| name.eq_ignore_ascii_case("msedge"))
    {
        args.extend(owned(EDGE_FLAGS));
    }
    args.extend(place);
    // Always, or the browser takes the scale of a screen it is not on.
    args.push(format!("--force-device-scale-factor={scale}"));
    args.push(format!("--user-data-dir={}", profile.display()));
    if extension.is_dir() {
        args.push(format!("--load-extension={}", extension.display()));
    }
    (browser.to_owned(), args)
}

#[cfg(any(not(windows), test))]
fn launch(env: &[(String, String)], chromium: &Path, profile: &Path, extension: &Path, scale: f32) -> Launch {
    // `env` becomes Chromium (it does not stay as a parent). The desktop's own Wayland display must not be found.
    let mut args: Vec<String> = ["-u", "WAYLAND_DISPLAY", "GDK_BACKEND=x11", "QT_QPA_PLATFORM=xcb"]
        .map(str::to_owned)
        .into();
    args.extend(env.iter().map(|(name, value)| format!("{name}={value}")));
    args.push(chromium.display().to_string());
    args.extend(FLAGS.iter().map(|flag| (*flag).to_owned()));
    if scale > 1.0 {
        args.push(format!("--force-device-scale-factor={scale}"));
    }
    args.push(format!("--user-data-dir={}", profile.display()));
    if extension.is_dir() {
        args.push(format!("--load-extension={}", extension.display()));
    }
    (PathBuf::from("/usr/bin/env"), args)
}

/// The reason for the operator, with what to do.
fn explain(error: &Error) -> String {
    match error {
        Error::Missing => {
            "The browser needs Xvfb, which is not installed. On Fedora: sudo dnf install xorg-x11-server-Xvfb. On Debian or \
             Ubuntu: sudo apt install xvfb."
                .to_owned()
        }
        Error::Unsupported => "The browser in this tab does not work on this system yet.".to_owned(),
        Error::Taken => {
            "The browser is open in another spidair. Close it there first (shift+f6), then try again.".to_owned()
        }
        Error::Server(_) | Error::Io(_) => format!("{error}."),
    }
}

/// Where the display's files go: the login session's own directory, else the agent's.
pub(crate) fn dir(agent: &Path) -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_dir())
        .map_or_else(|| agent.join("browser-agent/desk"), |dir| dir.join("spidair-desk"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chromium_goes_on_the_hidden_display_with_its_window_and_no_debug_port() {
        let env = [("DISPLAY".to_owned(), ":7".to_owned())];
        let extension = tempfile::tempdir().unwrap();
        let (program, args) = launch(&env, Path::new("/c"), Path::new("/p"), extension.path(), 2.0);
        assert_eq!(program, Path::new("/usr/bin/env"));
        assert_eq!(args[..2], ["-u", "WAYLAND_DISPLAY"]);
        let at = args.iter().position(|arg| arg == "/c").unwrap();
        assert!(args[..at].contains(&"DISPLAY=:7".to_owned()));
        assert!(args.contains(&"--force-device-scale-factor=2".to_owned()));
        assert!(
            !args
                .iter()
                .any(|arg| arg.contains("headless") || arg.contains("remote-debugging"))
        );
        let loaded = format!("--load-extension={}", extension.path().display());
        assert_eq!(args[args.len() - 2..], ["--user-data-dir=/p".to_owned(), loaded]);
        let (_, args) = launch(&env, Path::new("/c"), Path::new("/p"), Path::new("/none"), 1.0);
        assert!(
            !args.iter().any(|arg| arg.starts_with("--load-extension")),
            "a browser without the agent's side"
        );
        assert!(
            !args.iter().any(|arg| arg.starts_with("--force-device-scale")),
            "an ordinary screen"
        );
    }

    #[test]
    fn on_windows_the_browser_opens_on_the_display_with_its_own_profile() {
        let extension = tempfile::tempdir().unwrap();
        let place = || vec!["--window-position=-3000,0".to_owned()];
        let chrome = Path::new("/b/chrome.exe");
        let (program, args) = launch_on_windows(place(), chrome, Path::new("/p"), extension.path(), 1.5);
        assert_eq!(program, chrome);
        let loaded = format!("--load-extension={}", extension.path().display());
        for wanted in [
            "--window-position=-3000,0",
            "--force-device-scale-factor=1.5",
            "--user-data-dir=/p",
            &loaded,
        ] {
            assert!(args.iter().any(|arg| arg == wanted), "{wanted}: {args:?}");
        }
        let has = |args: &[String], part: &str| args.iter().any(|arg| arg.contains(part));
        assert!(!has(&args, "headless") && !has(&args, "remote-debugging") && !has(&args, "signin"));
        let edge = Path::new("/b/msedge.exe");
        let (_, args) = launch_on_windows(place(), edge, Path::new("/p"), Path::new("/none"), 1.0);
        assert!(
            has(&args, "--allow-browser-signin=false") && has(&args, "--disable-sync"),
            "{args:?}"
        );
        assert!(!has(&args, "--load-extension"));
    }

    #[test]
    fn the_displays_files_are_the_users_own() {
        let dir = dir(Path::new("/agent"));
        assert!(
            dir.ends_with("spidair-desk") || dir == Path::new("/agent/browser-agent/desk"),
            "{dir:?}"
        );
        assert!(explain(&Error::Unsupported).contains("this system"));
        assert!(explain(&Error::Server("gone".into())).ends_with("gone."));
    }

    #[test]
    fn a_missing_server_says_how_to_install_it() {
        assert!(explain(&Error::Missing).contains("sudo dnf install xorg-x11-server-Xvfb"));
    }
}

/// The host with a real hidden display and nothing real on it but a small X program. Without `Xvfb` the tests pass.
#[cfg(all(test, target_os = "linux"))]
mod display_tests {
    #![expect(clippy::unwrap_used, reason = "a test fails by panicking")]

    use std::sync::atomic::Ordering;

    use spidair_testkit::x_program::{XProgram, connect, wait};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;
    use crate::browser_host::fakes::{FakeProbe, FakeSpawner, write_daemon_file};
    use crate::browser_host::{BrowserHost, HostConfig, test_config};

    struct Fixture {
        config: HostConfig,
        host: BrowserHost,
        spawner: FakeSpawner,
        ui: UnboundedReceiver<UiRequest>,
        dir: tempfile::TempDir,
    }

    fn host(config: HostConfig, dir: &Path) -> (BrowserHost, FakeSpawner, UnboundedReceiver<UiRequest>) {
        let (tx, ui) = unbounded_channel();
        let probe = FakeProbe::new(false);
        let (open, file) = (probe.open.clone(), config.daemon_file.clone());
        let spawner = FakeSpawner::new(Arc::new(move |program, _| {
            if program.ends_with("node") {
                write_daemon_file(&file, 9010);
                open.store(true, Ordering::SeqCst);
            }
        }));
        let host = BrowserHost::with_deps(config, Box::new(spawner.clone()), Box::new(probe))
            .on_desk(DeskHost::new(dir.join("desk"), tx));
        (host, spawner, ui)
    }

    fn fixture() -> Option<Fixture> {
        // The tests of the display itself say when it cannot run here.
        std::process::Command::new("Xvfb")
            .arg("-help")
            .stderr(std::process::Stdio::null())
            .status()
            .ok()?;
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let (host, spawner, ui) = host(config.clone(), dir.path());
        Some(Fixture {
            config,
            host,
            spawner,
            ui,
            dir,
        })
    }

    /// What the screen was told since the last call, the display's own news left out.
    fn told(ui: &mut UnboundedReceiver<UiRequest>) -> Vec<BrowserRequest> {
        std::iter::from_fn(|| ui.try_recv().ok())
            .filter_map(|request| match request {
                UiRequest::Browser { request, .. } => Some(request),
                _ => None,
            })
            .filter(|request| !matches!(request, BrowserRequest::DeskNews))
            .collect()
    }

    #[tokio::test]
    async fn the_browser_starts_on_the_display_and_ends_with_it() {
        let Some(mut f) = fixture() else { return };
        let opened = f.host.open().await.unwrap();
        assert!(opened.chromium_started && opened.daemon_started);
        let programs = f.spawner.spawned_programs();
        assert_eq!(programs, [PathBuf::from("/usr/bin/env"), f.config.node.clone()]);
        let told_now = told(&mut f.ui);
        let [BrowserRequest::Desk(desk), BrowserRequest::Open(_)] = &told_now[..] else {
            panic!("the display, then the agent's side: {told_now:?}")
        };
        let (_, args) = f.spawner.spawned.lock().unwrap()[0].clone();
        let env = desk.browser_env();
        assert!(args.contains(&format!("DISPLAY={}", env[0].1)), "{args:?}");
        assert!(args.contains(&f.config.chromium.display().to_string()));

        // A window is open: another request starts nothing.
        let program = XProgram::open(&env);
        wait("the window", || desk.windows().browsers == 1);
        let again = f.host.open().await.unwrap();
        assert!(!again.chromium_started && !again.daemon_started);
        assert_eq!(f.spawner.spawned_programs().len(), 2);
        assert!(matches!(told(&mut f.ui)[..], [BrowserRequest::Desk(_)]), "shown again");
        // The operator closed the last one: he gets a new one.
        program.close_window();
        wait("no window", || desk.windows().browsers == 0);
        let again = f.host.open().await.unwrap();
        assert!(again.chromium_started && !again.daemon_started);
        assert!(matches!(
            told(&mut f.ui)[..],
            [BrowserRequest::Desk(_), BrowserRequest::Open(_)]
        ));

        f.host.close().await.unwrap();
        assert!(f.host.close().await.is_ok(), "none runs: nothing to refuse");
        assert!(f.spawner.killed().contains(&PathBuf::from("/usr/bin/env")));
        wait("the display's end", || !desk.is_alive());
    }

    #[tokio::test]
    async fn the_screen_hears_of_the_displays_news() {
        let Some(mut f) = fixture() else { return };
        f.host.open().await.unwrap();
        let is_news = |request: &UiRequest| {
            matches!(
                request,
                UiRequest::Browser {
                    request: BrowserRequest::DeskNews,
                    ..
                }
            )
        };
        wait("news", || {
            std::iter::from_fn(|| f.ui.try_recv().ok()).any(|request| is_news(&request))
        });
    }

    #[tokio::test]
    async fn a_missing_chromium_is_said_in_the_tab() {
        let Some(mut f) = fixture() else { return };
        std::fs::remove_file(&f.config.chromium).unwrap();
        let why = f.host.open().await.unwrap_err();
        assert!(why.contains("Chromium is not at"), "{why}");
        let told = told(&mut f.ui);
        assert!(
            matches!(&told[..], [BrowserRequest::OpenFailed(said)] if *said == why),
            "{told:?}"
        );
        assert_eq!(f.spawner.spawned_programs(), Vec::<PathBuf>::new());
    }

    #[tokio::test]
    async fn the_operators_browser_opens_without_the_agents_side() {
        let Some(mut f) = fixture() else { return };
        f.config.setup_error = Some("The fork is not built.".to_owned());
        let (mut host, spawner, mut ui) = host(f.config.clone(), f.dir.path());
        assert_eq!(host.open().await.unwrap_err(), "The fork is not built.");
        assert_eq!(spawner.spawned_programs(), [PathBuf::from("/usr/bin/env")]);
        assert!(matches!(told(&mut ui)[..], [BrowserRequest::Desk(_)]));
    }

    #[tokio::test]
    async fn without_a_display_the_agent_has_a_browser_and_the_tab_says_why_it_shows_none() {
        let Some(mut f) = fixture() else { return };
        // A file where the display's directory should be.
        std::fs::write(f.dir.path().join("desk"), "").unwrap();
        assert!(f.host.open().await.unwrap().chromium_started);
        let (program, args) = f.spawner.spawned.lock().unwrap().last().unwrap().clone();
        assert_eq!(program, f.config.chromium);
        assert!(args.contains(&"--headless=new".to_owned()));
        let said = told(&mut f.ui);
        assert!(
            matches!(&said[..], [BrowserRequest::OpenFailed(_), BrowserRequest::Open(_)]),
            "why, and what the agent does: {said:?}"
        );
        f.host.open().await.unwrap();
        assert!(
            matches!(told(&mut f.ui)[..], [BrowserRequest::OpenFailed(_)]),
            "connected once"
        );
        f.host.stop().await;
        assert!(f.spawner.killed().contains(&f.config.chromium));
    }

    #[tokio::test]
    async fn without_a_display_the_tab_follows_an_agents_side_that_runs_already() {
        let Some(f) = fixture() else { return };
        std::fs::write(f.dir.path().join("desk"), "").unwrap();
        write_daemon_file(&f.config.daemon_file, 9010);
        let (tx, mut ui) = unbounded_channel();
        let spawner = FakeSpawner::new(Arc::new(|_, _| {}));
        let mut host = BrowserHost::with_deps(
            f.config.clone(),
            Box::new(spawner.clone()),
            Box::new(FakeProbe::new(true)),
        )
        .on_desk(DeskHost::new(f.dir.path().join("desk"), tx));
        let opened = host.open().await.unwrap();
        assert!(opened.chromium_started && !opened.daemon_started);
        assert_eq!(spawner.spawned_programs(), std::slice::from_ref(&f.config.chromium));
        let said = told(&mut ui);
        assert!(
            matches!(said[..], [BrowserRequest::OpenFailed(_), BrowserRequest::Open(_)]),
            "{said:?}"
        );
    }

    #[tokio::test]
    async fn a_second_spidair_shows_the_browser_that_runs() {
        let Some(mut f) = fixture() else { return };
        f.host.open().await.unwrap();
        let first = told(&mut f.ui);
        let [BrowserRequest::Desk(desk), ..] = &first[..] else {
            panic!("{first:?}")
        };
        std::fs::create_dir_all(&f.config.profile).unwrap();
        let lock = f.config.profile.join("SingletonLock");
        std::os::unix::fs::symlink(format!("host-{}", std::process::id()), lock).unwrap();
        let (mut second, spawner, mut ui) = host(f.config.clone(), f.dir.path());
        assert!(!second.open().await.unwrap().chromium_started);
        assert!(!spawner.spawned_programs().contains(&PathBuf::from("/usr/bin/env")));
        let shown = told(&mut ui);
        let [BrowserRequest::Desk(same), ..] = &shown[..] else {
            panic!("{shown:?}")
        };
        assert_eq!(same.browser_env()[..2], desk.browser_env()[..2]);
        let refused = second.close().await.unwrap_err();
        assert!(refused.contains("another spidair"), "{refused}");
        assert!(matches!(told(&mut ui)[..], [BrowserRequest::Desk(_)]), "shown again");
        second.stop().await;
        assert!(desk.is_alive(), "it is the first one's");
    }

    #[tokio::test]
    async fn the_browser_of_another_spidair_is_not_closed_and_the_screen_says_why() {
        let Some(f) = fixture() else { return };
        std::fs::create_dir_all(&f.config.profile).unwrap();
        let lock = f.config.profile.join("SingletonLock");
        std::os::unix::fs::symlink(format!("host-{}", std::process::id()), lock).unwrap();
        let (host, _spawner, _ui) = host(f.config.clone(), f.dir.path());
        let (tx, mut said) = unbounded_channel();
        crate::browser_tool::close_for_user(Some(Arc::new(tokio::sync::Mutex::new(host))), tx);
        let said = tokio::time::timeout(std::time::Duration::from_secs(5), said.recv()).await;
        assert!(
            matches!(&said, Ok(Some(UiRequest::Notice { text })) if text.contains("another spidair")),
            "{said:?}"
        );
    }

    #[expect(clippy::mem_forget, reason = "the agent's tools hold the host at an exit")]
    #[tokio::test]
    async fn the_display_ends_with_the_engine_although_its_host_is_never_dropped() {
        let Some(mut f) = fixture() else { return };
        f.host.open().await.unwrap();
        let told = told(&mut f.ui);
        let [BrowserRequest::Desk(desk), ..] = &told[..] else {
            panic!("{told:?}")
        };
        assert!(connect(&desk.browser_env(), true).is_ok());
        std::mem::forget(f.host);
        crate::browser_host::stop_started();
        wait("the display's end", || !desk.is_alive());
    }

    #[tokio::test]
    async fn a_dropped_host_ends_its_display() {
        let Some(mut f) = fixture() else { return };
        f.host.open().await.unwrap();
        let told = told(&mut f.ui);
        let [BrowserRequest::Desk(desk), ..] = &told[..] else {
            panic!("{told:?}")
        };
        let desk = Arc::clone(desk);
        drop(f.host);
        wait("the display's end", || !desk.is_alive());
    }
}
