//! The headless Chrome behind the pool: launch with its own profile, consent cookie, tab setup, close.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use chromiumoxide::cdp::browser_protocol::network::{
    BlockPattern, CookieParam, SetBlockedUrLsParams, SetUserAgentOverrideParams,
};
use chromiumoxide::cdp::browser_protocol::page::AddScriptToEvaluateOnNewDocumentParams;
use chromiumoxide::cdp::browser_protocol::target::CreateTargetParams;
use chromiumoxide::error::CdpError;
use chromiumoxide::{Browser, BrowserConfig, Page};
use futures::StreamExt as _;
use spidair_proctree::ProcessTree;
use tokio::task::JoinHandle;

use crate::SearchError;

/// Chrome flags without `--`, on top of headless=new, mute-audio and the profile dir (chromiumoxide's own defaults are off: they
/// include `--enable-automation`, which Google sees).
const FLAGS: [&str; 15] = [
    "no-first-run",
    "no-default-browser-check",
    "disable-sync",
    "disable-extensions",
    "disable-component-update",
    "disable-default-apps",
    "disable-breakpad",
    "disable-features=Translate,MediaRouter,OptimizationHints",
    "disable-blink-features=AutomationControlled",
    "disable-background-timer-throttling",
    "disable-backgrounding-occluded-windows",
    "disable-renderer-backgrounding",
    "password-store=basic",
    "use-mock-keychain",
    "blink-settings=imagesEnabled=false",
];

/// Set to `1` by `tools/gate.sh` on GitHub's Linux runners (where Chrome's sandbox cannot start) to run Chrome with `--no-sandbox`.
const NO_SANDBOX_ENV: &str = "SPIDAIR_BROWSER_NO_SANDBOX";

/// Requests every tab blocks (fonts, images and media Gemini does not need for text answers).
const BLOCKED: [&str; 12] = [
    "*://fonts.gstatic.com/*",
    "*://*:*/*.woff2",
    "*://*:*/*.woff",
    "*://*:*/*.ttf",
    "*://*:*/*.png",
    "*://*:*/*.jpg",
    "*://*:*/*.jpeg",
    "*://*:*/*.gif",
    "*://*:*/*.webp",
    "*://*:*/*.mp4",
    "*://*:*/*.webm",
    "*://*:*/*.mp3",
];

/// Records what the page copies to the clipboard (the Copy button fallback reads `window.__copied`).
const CLIPBOARD_HOOK: &str = r"(() => {
  window.__copied = [];
  const c = navigator.clipboard; if (!c) return;
  const ow = c.writeText && c.writeText.bind(c);
  c.writeText = async (t) => { window.__copied.push(String(t)); try { return await ow(t); } catch (e) {} };
})();";

/// A running browser and the task that drives its CDP connection.
#[derive(Debug)]
pub(crate) struct Session {
    browser: Browser,
    handler: JoinHandle<()>,
    _profile: ProfileLease,
    user_agent: String,
    /// Browser process id (for RSS measurements). Taken when the browser is ended, so an ended session has none.
    pub(crate) pid: Option<u32>,
}

/// The browsers this process runs, by root pid, each with the [`ProcessTree`] that ends its processes: on Windows a Job
/// Object, which reaches helpers that outlive the root. [`stop_all`] ends them when the engine exits, whatever mode it
/// runs in and whether or not the pool's owner got to shut its pool down.
static RUNNING: Mutex<Vec<(u32, ProcessTree)>> = Mutex::new(Vec::new());

fn track(pid: u32, tree: ProcessTree) {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner).push((pid, tree));
}

/// Forgets the browser whose root is `pid`, returning its process tree (`None` when it is not tracked).
fn untrack(pid: u32) -> Option<ProcessTree> {
    let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    let at = running.iter().position(|(root, _)| *root == pid)?;
    Some(running.swap_remove(at).1)
}

/// Ends every browser this process still runs, with all of its processes. Synchronous: it is called as the engine
/// exits, which runs no destructors, so a pool that was never dropped is ended here.
pub(crate) fn stop_all() {
    let roots: Vec<u32> = RUNNING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|(pid, _)| *pid)
        .collect();
    for pid in roots {
        stop_root(pid);
    }
}

/// Ends the browser whose root is `pid`, with all of its processes, and forgets it.
pub(crate) fn stop_root(pid: u32) {
    let tree = untrack(pid);
    spidair_proctree::kill(&spidair_proctree::tree_pids(pid));
    if let Some(tree) = tree {
        tree.kill();
    }
}

/// A profile directory for one browser: `profile`, or a temporary one when another process holds it.
#[derive(Debug)]
struct ProfileLease {
    path: std::path::PathBuf,
    _lock: Option<File>,
    _temp: Option<tempfile::TempDir>,
}

/// Takes the profile lock (`.spidair-profile.lock` in the profile dir) or a temporary profile beside it.
fn lease_profile(profile: &Path) -> std::io::Result<ProfileLease> {
    std::fs::create_dir_all(profile)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(profile.join(".spidair-profile.lock"))?;
    match lock.try_lock() {
        Ok(()) => {
            return Ok(ProfileLease {
                path: profile.to_path_buf(),
                _lock: Some(lock),
                _temp: None,
            });
        }
        // Another browser has it, which is what the temporary one is for.
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(e)) => spidair_types::log_line(&format!(
            "the browser profile {} cannot be locked ({e}): a temporary one is used, without its cookies",
            profile.display()
        )),
    }
    let temp = tempfile::tempdir()?;
    Ok(ProfileLease {
        path: temp.path().to_path_buf(),
        _lock: None,
        _temp: Some(temp),
    })
}

/// Launches `exe` headless on `profile` and sets Google's consent cookie.
pub(crate) async fn launch(exe: &Path, profile: &Path, launch_timeout: Duration) -> Result<Session, SearchError> {
    let unavailable = |e: &dyn std::fmt::Display| SearchError::Unavailable(format!("browser {}: {e}", exe.display()));
    let lease = lease_profile(profile).map_err(|e| unavailable(&e))?;
    let builder = BrowserConfig::builder()
        .chrome_executable(exe)
        .user_data_dir(&lease.path)
        .new_headless_mode()
        .disable_default_args()
        .args(FLAGS)
        .viewport(None)
        .window_size(1280, 900)
        .launch_timeout(launch_timeout)
        .request_timeout(Duration::from_secs(15));
    // Chrome's own sandbox needs unprivileged user namespaces, which Ubuntu 24.04 restricts by AppArmor: the CI runner
    // sets this to run the browser tests. A user never needs it, so it is not on by default.
    let builder = if std::env::var(NO_SANDBOX_ENV).is_ok_and(|v| v == "1") {
        builder.no_sandbox()
    } else {
        builder
    };
    let config = builder.build().map_err(|e| unavailable(&e))?;
    let (mut browser, mut handler) = Browser::launch(config).await.map_err(|e| unavailable(&e))?;
    // The handler only yields errors for a broken connection.
    let handler = tokio::spawn(async move { while let Some(Ok(())) = handler.next().await {} });
    let pid = browser.get_mut_child().and_then(|c| c.as_mut_inner().id());
    // Before any await: the Job Object takes the browser before its helpers start (Windows; a no-op on Unix).
    if let Some(pid) = pid {
        track(pid, ProcessTree::assign(Some(pid)));
    }
    let mut session = Session {
        browser,
        handler,
        _profile: lease,
        user_agent: String::new(),
        pid,
    };
    let setup = async {
        session.browser.set_cookies(consent_cookies()).await?;
        let ua = session.browser.user_agent().await?;
        Ok::<_, CdpError>(ua.replace("HeadlessChrome", "Chrome"))
    };
    match setup.await {
        Ok(ua) => {
            session.user_agent = ua;
            Ok(session)
        }
        Err(e) => {
            session.close().await;
            Err(unavailable(&e))
        }
    }
}

/// `SOCS=CAI` on `.google.com`: consent answered (only necessary cookies), so no consent dialog appears.
fn consent_cookies() -> Vec<CookieParam> {
    let mut socs = CookieParam::new("SOCS", "CAI");
    socs.domain = Some(".google.com".into());
    socs.path = Some("/".into());
    socs.secure = Some(true);
    vec![socs]
}

impl Session {
    /// True while the browser process and its connection live.
    pub(crate) fn alive(&mut self) -> bool {
        // A closed connection leaves the handler pending, so the process exit is checked too.
        !self.handler.is_finished() && matches!(self.browser.try_wait(), Ok(None))
    }

    /// A new tab set up for Gemini (desktop user agent, blocked media, clipboard hook) and navigated to `url`.
    pub(crate) async fn open_tab(&self, url: &str) -> Result<Page, CdpError> {
        // Its own window: in a shared window only the front tab is visible and hidden tabs stop rendering answers.
        let mut target = CreateTargetParams::new("about:blank");
        target.new_window = Some(true);
        let page = self.browser.new_page(target).await?;
        page.execute(SetUserAgentOverrideParams::new(self.user_agent.clone()))
            .await?;
        let patterns = BLOCKED.iter().map(|p| BlockPattern::new(*p, true)).collect::<Vec<_>>();
        page.execute(SetBlockedUrLsParams {
            url_patterns: Some(patterns),
        })
        .await?;
        page.execute(AddScriptToEvaluateOnNewDocumentParams::new(CLIPBOARD_HOOK))
            .await?;
        super::tab::navigate(&page, url).await?;
        Ok(page)
    }

    /// Open page targets in the browser (tests check that dropped asks do not leak pages).
    #[cfg(test)]
    pub(crate) async fn page_count(&self) -> usize {
        self.browser.pages().await.map_or(0, |pages| pages.len())
    }

    /// Closes the browser: asks it to exit, then ends whatever of its tree is still running. The tree is read before
    /// the exit, because a helper whose browser has exited is no longer under its pid.
    pub(crate) async fn close(mut self) {
        let tree = self.pid.map(spidair_proctree::tree_pids).unwrap_or_default();
        if !matches!(
            tokio::time::timeout(Duration::from_secs(3), self.browser.close()).await,
            Ok(Ok(_))
        ) {
            let _ = self.browser.kill().await;
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), self.browser.wait()).await;
        self.handler.abort();
        self.end_tree(&tree);
    }

    /// Forgets this browser and ends the processes `tree` names, then its process tree (Windows: its Job Object, which
    /// ends the helpers that outlived the root).
    fn end_tree(&mut self, tree: &[u32]) {
        spidair_proctree::kill(tree);
        if let Some(process_tree) = self.pid.take().and_then(untrack) {
            process_tree.kill();
        }
    }
}

impl Drop for Session {
    /// A session dropped without [`Session::close`] (its pool went away) ends its tree too.
    fn drop(&mut self) {
        let tree = self.pid.map(spidair_proctree::tree_pids).unwrap_or_default();
        self.end_tree(&tree);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_held_profile_gives_the_next_browser_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let first = super::lease_profile(dir.path()).unwrap();
        assert_eq!(first.path, dir.path());
        assert_ne!(super::lease_profile(dir.path()).unwrap().path, dir.path());
        drop(first);
        assert_eq!(super::lease_profile(dir.path()).unwrap().path, dir.path());
    }
}
