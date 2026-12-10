//! The refresh worker: one thread fetches the snapshot every `refresh` and hands each result to the UI thread, which
//! picks up the newest one with [`Feed::latest`] on its tick. The UI never waits for Prometheus.
//!
//! The worker refreshes every `refresh` while the UI says the tab is shown ([`Feed::set_shown`]), and once per
//! [`HIDDEN_REFRESH`] while it is hidden, so the tab's badge stays current without polling Prometheus for a tab nobody
//! looks at.
//!
//! The thread ends when the [`Feed`] is dropped (the next send or wait sees the channels closed).

use std::collections::BTreeMap;
use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// The refresh interval while the tab is hidden: one poll every five minutes keeps the badge current.
pub const HIDDEN_REFRESH: Duration = Duration::from_secs(300);

use crate::prom::{PromClient, PromError};
use crate::settings::HomelabSettings;
use crate::snapshot::{Snapshot, fetch};

/// The outcome of one refresh.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    /// The queries answered.
    Ready(Box<Snapshot>),
    /// The round failed: [`PromError::Unreachable`] is the "Prometheus unreachable" state, not a fault in the tab.
    Error {
        /// Why the round failed.
        error: PromError,
        /// When it failed.
        at: SystemTime,
    },
}

/// What the UI tells the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    /// Refresh now.
    Refresh,
    /// The tab is shown (`true`) or hidden (`false`): the refresh interval follows it.
    Shown(bool),
}

/// The UI's end of the worker: its statuses, and a way to ask for a refresh now.
#[derive(Debug)]
pub struct Feed {
    statuses: Receiver<Status>,
    requests: Sender<Request>,
}

impl Feed {
    /// Starts the worker for `settings` (its URL and refresh). The first refresh runs at once.
    pub fn spawn(settings: &HomelabSettings) -> io::Result<Self> {
        let client = PromClient::new(&settings.url).map_err(io::Error::other)?;
        let (status_tx, statuses) = mpsc::channel();
        let (requests, request_rx) = mpsc::channel();
        let refresh = settings.refresh;
        let gpu_boxes = settings.gpu_boxes.clone();
        thread::Builder::new()
            .name("homelab-feed".to_owned())
            .spawn(move || run(&client, &gpu_boxes, refresh, &request_rx, &status_tx))?;
        Ok(Self { statuses, requests })
    }

    /// The newest status the worker sent since the last call, if any. Older ones in between are dropped.
    pub fn latest(&self) -> Option<Status> {
        self.statuses.try_iter().last()
    }

    /// Asks the worker to refresh now instead of at the next interval (a request while one runs is queued once).
    pub fn refresh_now(&self) {
        // A closed channel means the worker has ended; there is nothing left to refresh.
        let _ = self.requests.send(Request::Refresh);
    }

    /// Tells the worker whether the tab is shown: shown, it refreshes every `refresh`; hidden, every [`HIDDEN_REFRESH`].
    /// The worker starts hidden.
    pub fn set_shown(&self, shown: bool) {
        let _ = self.requests.send(Request::Shown(shown));
    }
}

fn run(
    client: &PromClient,
    gpu_boxes: &BTreeMap<String, String>,
    refresh: Duration,
    requests: &Receiver<Request>,
    statuses: &Sender<Status>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            let error = PromError::Unreachable(format!("no runtime for the refresh: {error}"));
            let _ = statuses.send(Status::Error {
                error,
                at: SystemTime::now(),
            });
            return;
        }
    };
    let mut shown = false;
    loop {
        let status = match runtime.block_on(fetch(client, gpu_boxes)) {
            Ok(snapshot) => Status::Ready(Box::new(snapshot)),
            Err(error) => Status::Error {
                error,
                at: SystemTime::now(),
            },
        };
        if statuses.send(status).is_err() {
            return;
        }
        let fetched = Instant::now();
        // Wait for the next refresh: the interval follows the tab's visibility, and a shown tab whose last round is
        // already older than `refresh` refreshes at once.
        loop {
            let interval = if shown { refresh } else { HIDDEN_REFRESH };
            let wait = (fetched + interval).saturating_duration_since(Instant::now());
            match requests.recv_timeout(wait) {
                Ok(Request::Shown(now_shown)) => shown = now_shown,
                Ok(Request::Refresh) | Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if shown && fetched.elapsed() >= refresh {
                break;
            }
        }
        // Several requests while a round ran are one refresh; a visibility change among them still applies.
        while let Ok(request) = requests.try_recv() {
            if let Request::Shown(now_shown) = request {
                shown = now_shown;
            }
        }
    }
}
