//! Gemini answers from a small warm pool of headless Chrome tabs: a FIFO queue in front of the tabs, an answer
//! cache, fewer tabs when answers slow down, a pause after limit messages, and an idle shutdown.

mod backoff;
mod browser;
mod cache;
mod platform;
mod tab;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use chromiumoxide::Page;
use spidair_types::CancelToken;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

use self::backoff::{Backoff, Change, Cooldown};
use self::browser::Session;
use self::cache::Cache;
use self::tab::TabError;
use crate::{SearchConfig, SearchError, Source};

/// A Gemini answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    /// Answer text (markdown).
    pub text: String,
    /// The pages the answer was grounded in; empty when the answer cited none.
    pub sources: Vec<Source>,
    /// Seconds the answer took.
    pub secs: f64,
    /// True when it came from the answer cache.
    pub cached: bool,
}

/// Pool settings; tests point `base_url` at a local fixture.
#[derive(Debug, Clone)]
pub(crate) struct Opts {
    pub(crate) browser: Option<PathBuf>,
    pub(crate) profile: PathBuf,
    pub(crate) tabs: usize,
    pub(crate) base_url: String,
    pub(crate) timeout: Duration,
    pub(crate) launch_timeout: Duration,
    pub(crate) idle: Duration,
    pub(crate) cooldown: Duration,
}

impl Opts {
    fn from_cfg(cfg: &SearchConfig) -> Self {
        Self {
            browser: cfg.browser.clone(),
            profile: cfg.gemini_profile_dir(),
            tabs: cfg.gemini_tabs.max(1),
            base_url: "https://gemini.google.com".into(),
            timeout: Duration::from_mins(1),
            launch_timeout: Duration::from_secs(20),
            idle: Duration::from_mins(10),
            cooldown: Duration::from_mins(1),
        }
    }
}

/// A lazy pool of Gemini browser tabs; launches the browser on the first question.
#[derive(Debug)]
pub struct GeminiPool {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    opts: Opts,
    /// One permit per active tab; tokio's semaphore is FIFO, so it is the queue.
    slots: Arc<Semaphore>,
    run: tokio::sync::Mutex<Option<Running>>,
    state: Mutex<State>,
}

#[derive(Debug)]
struct Running {
    session: Session,
    free: Vec<Tab>,
    generation: u64,
}

#[derive(Debug)]
struct Tab {
    page: Page,
    /// The tab shows (or is loading) an empty chat.
    fresh: bool,
    generation: u64,
}

/// Longest wait for a new tab.
const TAB_OPEN: Duration = Duration::from_secs(15);
/// Longest wait for a dropped ask's tab to reset to the app page.
const RESET: Duration = Duration::from_secs(5);

type Shared = Arc<Result<Answer, SearchError>>;

#[derive(Debug)]
struct State {
    cache: Cache,
    backoff: Backoff,
    cooldown: Cooldown,
    inflight: HashMap<String, watch::Receiver<Option<Shared>>>,
    /// Permits to drop on release because the back-off took tabs out of service.
    withheld: usize,
    busy: usize,
    last_use: Instant,
    generation: u64,
    pid: Option<u32>,
    /// (reset secs, gemini secs) per answered question, for the benchmark.
    timings: Vec<[f64; 2]>,
}

impl GeminiPool {
    /// A pool for `cfg`; starts nothing yet.
    pub fn new(cfg: &SearchConfig) -> Self {
        Self::with_opts(Opts::from_cfg(cfg))
    }

    /// The browser the pool would drive for `configured` (`SPIDAIR_BROWSER` or the config's `browser`), or `None`. Starts
    /// nothing and logs nothing; `ext doctor` reports it.
    pub fn browser_path(configured: Option<&Path>) -> Option<PathBuf> {
        platform::lookup(configured)
    }

    /// True when the browser this pool would drive is not installed: the check `gemini_answer` makes before the tool
    /// set offers it. Looks the binary up and starts nothing.
    pub(crate) fn browser_missing(&self) -> bool {
        platform::find_browser(self.inner.opts.browser.as_deref()).is_none()
    }

    /// True when a browser is there to ask: the check `reuse_scout` makes before it asks for repo hints.
    pub(crate) fn available(&self) -> bool {
        !self.browser_missing()
    }

    /// Why the tool cannot run: `None` when its browser is there.
    pub(crate) fn browser_unavailable(&self) -> Option<String> {
        self.browser_missing()
            .then(|| platform::missing_reason(self.inner.opts.browser.as_deref()))
    }

    pub(crate) fn with_opts(opts: Opts) -> Self {
        let state = State {
            cache: Cache::new(cache::TTL, cache::CAP),
            backoff: Backoff::new(opts.tabs),
            cooldown: Cooldown::new(opts.cooldown),
            inflight: HashMap::new(),
            withheld: 0,
            busy: 0,
            last_use: Instant::now(),
            generation: 0,
            pid: None,
            timings: Vec::new(),
        };
        let inner = Inner {
            slots: Arc::new(Semaphore::new(opts.tabs)),
            opts,
            run: tokio::sync::Mutex::new(None),
            state: Mutex::new(state),
        };
        Self { inner: Arc::new(inner) }
    }

    /// Asks Gemini `question`; stops when `cancel` fires.
    pub async fn ask(&self, question: &str, cancel: &CancelToken) -> Result<Answer, SearchError> {
        let key = cache::normalize(question);
        if key.is_empty() {
            return Err(SearchError::Parse("empty question".into()));
        }
        loop {
            let done = match self.inner.join(&key) {
                Join::Hit(hit) => Some(Ok(hit)),
                Join::Lead(tx) => Some(self.lead(tx, &key, question, cancel).await),
                Join::Follow(rx) => follow(rx, cancel).await,
            };
            if let Some(result) = done {
                return result;
            }
        }
    }

    /// Asks as the first asker of `key` and shares the result with the asks that wait on it.
    async fn lead(
        &self,
        tx: watch::Sender<Option<Shared>>,
        key: &str,
        question: &str,
        cancel: &CancelToken,
    ) -> Result<Answer, SearchError> {
        let guard = Inflight {
            inner: &self.inner,
            key,
        };
        let result = self.inner.ask_new(key, question, cancel).await;
        drop(guard); // before the send, so woken followers never find the finished entry
        let _ = tx.send(Some(Arc::new(share(&result))));
        result
    }

    /// Closes the browser if it runs.
    pub async fn shutdown(&self) {
        let running = self.inner.run.lock().await.take();
        self.inner.lock().generation += 1;
        if let Some(r) = running {
            r.session.close().await;
        }
    }

    /// Benchmark hook: launches the browser and warms the tabs without asking anything.
    #[doc(hidden)]
    pub async fn warm(&self) -> Result<(), SearchError> {
        let tab = self.inner.take_tab().await?;
        self.inner.return_tab(tab).await;
        Ok(())
    }

    /// Benchmark hook: browser pid, active tabs, and (reset secs, gemini secs) per answered question.
    #[doc(hidden)]
    pub fn bench_stats(&self) -> (Option<u32>, usize, Vec<[f64; 2]>) {
        let st = self.inner.lock();
        (st.pid, st.backoff.active(), st.timings.clone())
    }
}

/// Ends every browser this process runs, with all of its processes. The engine calls it as it exits (see
/// [`browser::stop_all`]); a pool that was shut down has none left.
pub fn stop_browsers() {
    browser::stop_all();
}

/// How an ask joins the cache and the asks already running.
enum Join {
    Hit(Answer),
    /// First ask for this question: it asks and shares the result.
    Lead(watch::Sender<Option<Shared>>),
    /// The same question is already being asked: wait for its result.
    Follow(watch::Receiver<Option<Shared>>),
}

/// The leader's result; `None` when the leader was cancelled or dropped (then ask again, maybe as the leader).
async fn follow(mut rx: watch::Receiver<Option<Shared>>, cancel: &CancelToken) -> Option<Result<Answer, SearchError>> {
    let shared = tokio::select! {
        () = cancel.cancelled() => return Some(Err(SearchError::Cancelled)),
        r = rx.wait_for(Option::is_some) => r.ok().and_then(|v| v.clone()),
    };
    match shared.as_deref() {
        None | Some(Err(SearchError::Cancelled)) => None,
        Some(r) => Some(share(r)),
    }
}

/// Removes the in-flight entry when the leading ask ends (also when it is dropped).
struct Inflight<'a> {
    inner: &'a Inner,
    key: &'a str,
}

impl Drop for Inflight<'_> {
    fn drop(&mut self) {
        self.inner.lock().inflight.remove(self.key);
    }
}

/// The tab and slot permit of one ask, and the ask's busy count (the idle timer leaves the browser alone meanwhile).
/// An ask future dropped mid-answer (a caller's timeout, a select) never reaches its normal exit, so the lease does
/// it on drop: a held tab is reset to the app page and given back to the pool, and only then is the permit released,
/// so no other ask takes a slot while the tab is still in use.
struct Lease {
    inner: Arc<Inner>,
    tab: Option<Tab>,
    permit: Option<OwnedSemaphorePermit>,
}

impl Lease {
    fn new(inner: &Arc<Inner>, permit: OwnedSemaphorePermit) -> Self {
        let mut st = inner.lock();
        st.busy += 1;
        st.last_use = Instant::now();
        Self {
            inner: Arc::clone(inner),
            tab: None,
            permit: Some(permit),
        }
    }

    fn tab(&mut self) -> Result<&mut Tab, SearchError> {
        self.tab
            .as_mut()
            .ok_or_else(|| SearchError::Unavailable("internal: the ask lost its tab".into()))
    }

    fn take_tab(&mut self) -> Result<Tab, SearchError> {
        self.tab
            .take()
            .ok_or_else(|| SearchError::Unavailable("internal: the ask lost its tab".into()))
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut st = self.inner.lock();
        st.busy -= 1;
        st.last_use = Instant::now();
        drop(st);
        let Some(permit) = self.permit.take() else { return };
        match (self.tab.take(), tokio::runtime::Handle::try_current()) {
            (Some(tab), Ok(handle)) => drop(handle.spawn(Arc::clone(&self.inner).reclaim(tab, permit))),
            _ => self.inner.release(permit),
        }
    }
}

/// A copy of `result` for the asks that waited on the same question.
fn share(result: &Result<Answer, SearchError>) -> Result<Answer, SearchError> {
    match result {
        Ok(a) => Ok(a.clone()),
        Err(SearchError::Timeout) => Err(SearchError::Timeout),
        Err(SearchError::Cancelled) => Err(SearchError::Cancelled),
        Err(SearchError::Blocked(s)) => Err(SearchError::Blocked(s.clone())),
        Err(other) => Err(SearchError::Unavailable(other.to_string())),
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn join(&self, key: &str) -> Join {
        let mut st = self.lock();
        if let Some(hit) = st.cache.get(key, Instant::now()) {
            return Join::Hit(hit);
        }
        if let Some(rx) = st.inflight.get(key) {
            return Join::Follow(rx.clone());
        }
        let (tx, rx) = watch::channel(None);
        st.inflight.insert(key.to_owned(), rx);
        Join::Lead(tx)
    }

    fn app_url(&self) -> String {
        format!("{}/app", self.opts.base_url.trim_end_matches('/'))
    }

    /// Asks on a tab, queueing for one unless the pool pauses after a limit message.
    async fn ask_new(self: &Arc<Self>, key: &str, question: &str, cancel: &CancelToken) -> Result<Answer, SearchError> {
        let start = Instant::now();
        if let Some(left) = self.lock().cooldown.remaining(start) {
            return Err(SearchError::Blocked(format!(
                "Gemini paused for {} s after a limit message",
                left.as_secs()
            )));
        }
        let permit = tokio::select! {
            () = cancel.cancelled() => return Err(SearchError::Cancelled),
            p = Arc::clone(&self.slots).acquire_owned() => p.map_err(|_| SearchError::Unavailable("pool closed".into()))?,
        };
        if let Some(left) = self.lock().cooldown.remaining(Instant::now()) {
            return Err(SearchError::Blocked(format!(
                "Gemini paused for {} s after a limit message",
                left.as_secs()
            )));
        }
        let mut lease = Lease::new(self, permit);
        self.ask_on_tab(&mut lease, key, question, cancel, start).await
    }

    /// Asks on a free tab, retrying once on a fresh tab or browser when the first one died.
    async fn ask_on_tab(
        self: &Arc<Self>,
        lease: &mut Lease,
        key: &str,
        question: &str,
        cancel: &CancelToken,
        start: Instant,
    ) -> Result<Answer, SearchError> {
        let deadline = Instant::now() + self.opts.timeout;
        let app_url = self.app_url();
        let mut retried = false;
        let result = loop {
            lease.tab = Some(self.take_tab().await?);
            let tab = lease.tab()?;
            match tab::ask(&tab.page, &app_url, question, tab.fresh, deadline, cancel).await {
                Err(TabError::Dead(_)) if !retried => {
                    retried = true;
                    self.discard(lease.take_tab()?).await;
                }
                r => break r,
            }
        };
        lease.tab()?.fresh = false;
        match result {
            Ok(out) => {
                self.return_tab(lease.take_tab()?).await;
                Ok(self.answered(key, out, start))
            }
            Err(TabError::Dead(e)) => {
                self.discard(lease.take_tab()?).await;
                Err(SearchError::Unavailable(format!("browser tab died: {e}")))
            }
            Err(e) => {
                if matches!(e, TabError::Timeout | TabError::Cancelled) {
                    // Leave the half-done chat; the tab loads a new one while it waits for the next question.
                    let tab = lease.tab()?;
                    tab.fresh = tab::navigate(&tab.page, &app_url).await.is_ok();
                }
                self.return_tab(lease.take_tab()?).await;
                Err(self.failure(e))
            }
        }
    }

    /// Resets a tab that a dropped ask left mid-answer, then gives the tab and the permit back. A tab that cannot
    /// be reset is discarded (closing the browser when it is the browser that died).
    async fn reclaim(self: Arc<Self>, mut tab: Tab, permit: OwnedSemaphorePermit) {
        let reset = tokio::time::timeout(RESET, tab::navigate(&tab.page, &self.app_url())).await;
        if matches!(reset, Ok(Ok(()))) {
            tab.fresh = true;
            self.return_tab(tab).await;
        } else {
            self.discard(tab).await;
        }
        self.release(permit);
    }

    /// Books a good answer: cache, timings, cooldown reset, back-off.
    fn answered(&self, key: &str, out: tab::Outcome, start: Instant) -> Answer {
        let answer = Answer {
            text: out.text,
            sources: out.sources,
            secs: start.elapsed().as_secs_f64(),
            cached: false,
        };
        let mut st = self.lock();
        st.cooldown.clear();
        st.timings.push([out.reset_secs, out.gemini_secs]);
        st.cache.put(key.to_owned(), answer.clone(), Instant::now());
        match st.backoff.record(out.reset_secs + out.gemini_secs) {
            Change::Shrink => st.withheld += 1,
            Change::Grow if st.withheld > 0 => st.withheld -= 1,
            Change::Grow => self.slots.add_permits(1),
            Change::Keep => {}
        }
        answer
    }

    /// The error for a failed question; a limit message starts the pool-wide pause.
    fn failure(&self, e: TabError) -> SearchError {
        match e {
            TabError::Timeout => SearchError::Timeout,
            TabError::Cancelled => SearchError::Cancelled,
            TabError::Blocked(text) => {
                let pause = self.lock().cooldown.strike(Instant::now());
                SearchError::Blocked(format!("{text} (Gemini paused for {} s)", pause.as_secs()))
            }
            TabError::Failed(m) => SearchError::Parse(m),
            TabError::Dead(m) => SearchError::Unavailable(m),
        }
    }

    /// Gives the permit back, or drops it while the back-off holds tabs out of service.
    fn release(&self, permit: OwnedSemaphorePermit) {
        let mut st = self.lock();
        if st.withheld > 0 {
            st.withheld -= 1;
            permit.forget();
        }
    }

    /// A free tab, launching the browser (with all warm tabs) when it is not running.
    async fn take_tab(self: &Arc<Self>) -> Result<Tab, SearchError> {
        let mut run = self.run.lock().await;
        if let Some(r) = run.take_if(|r| !r.session.alive()) {
            r.session.close().await;
        }
        let running = match &mut *run {
            Some(r) => r,
            empty => empty.insert(self.launch().await?),
        };
        if let Some(tab) = running.free.pop() {
            return Ok(tab);
        }
        let page = tokio::time::timeout(TAB_OPEN, running.session.open_tab(&self.app_url()))
            .await
            .map_err(|_| SearchError::Unavailable("new tab: timed out".into()))?
            .map_err(|e| SearchError::Unavailable(format!("new tab: {e}")))?;
        Ok(Tab {
            page,
            fresh: true,
            generation: running.generation,
        })
    }

    async fn launch(self: &Arc<Self>) -> Result<Running, SearchError> {
        let configured = self.opts.browser.as_deref();
        let exe = platform::find_browser(configured)
            .ok_or_else(|| SearchError::Unavailable(platform::missing_reason(configured)))?;
        let session = browser::launch(&exe, &self.opts.profile, self.opts.launch_timeout).await?;
        let url = self.app_url();
        let open = (0..self.opts.tabs).map(|_| tokio::time::timeout(TAB_OPEN, session.open_tab(&url)));
        let pages = futures::future::join_all(open).await;
        let generation = {
            let mut st = self.lock();
            st.generation += 1;
            st.pid = session.pid;
            st.last_use = Instant::now();
            st.generation
        };
        let free = pages
            .into_iter()
            .filter_map(|p| p.ok().and_then(Result::ok))
            .map(|page| Tab {
                page,
                fresh: true,
                generation,
            })
            .collect();
        tokio::spawn(idle_watch(Arc::downgrade(self), generation));
        Ok(Running {
            session,
            free,
            generation,
        })
    }

    async fn return_tab(self: &Arc<Self>, tab: Tab) {
        let inner = self.clone();
        handoff(async move {
            let mut run = inner.run.lock().await;
            if let Some(r) = run.as_mut().filter(|r| r.generation == tab.generation) {
                r.free.push(tab);
            }
        })
        .await;
    }

    /// Drops a tab that stopped answering; closes the browser too when it is the browser that died.
    async fn discard(self: &Arc<Self>, tab: Tab) {
        let inner = self.clone();
        handoff(async move {
            let mut run = inner.run.lock().await;
            let Some(r) = run.as_mut().filter(|r| r.generation == tab.generation) else {
                return;
            };
            if r.session.alive() {
                let _ = tokio::time::timeout(Duration::from_secs(2), tab.page.close()).await;
            } else if let Some(r) = run.take() {
                r.session.close().await;
            }
        })
        .await;
    }

    /// Closes the browser of `generation` if it still runs.
    async fn close_generation(&self, generation: u64) {
        let mut run = self.run.lock().await;
        if let Some(r) = run.take_if(|r| r.generation == generation) {
            r.session.close().await;
        }
    }
}

/// Runs a tab handoff on its own task so a dropped caller cannot take the tab with it.
async fn handoff(task: impl Future<Output = ()> + Send + 'static) {
    let _ = tokio::spawn(task).await;
}

/// Closes the browser of `generation` after `idle` without asks; ends when the pool or that browser is gone.
async fn idle_watch(pool: Weak<Inner>, generation: u64) {
    loop {
        let Some(inner) = pool.upgrade() else { return };
        let (current, busy, idle_for) = {
            let st = inner.lock();
            (st.generation == generation, st.busy > 0, st.last_use.elapsed())
        };
        if !current {
            return;
        }
        if !busy && idle_for >= inner.opts.idle {
            inner.close_generation(generation).await;
            return;
        }
        let wait = inner.opts.idle.saturating_sub(idle_for).max(Duration::from_millis(50));
        drop(inner);
        tokio::time::sleep(wait).await;
    }
}
