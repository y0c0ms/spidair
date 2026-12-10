//! The data behind the Homelab side-panel tab: a read-only Prometheus client, one snapshot per refresh (nodes, unhealthy
//! pods, firing alerts, node usage, PVCs, GPUs), and a worker thread that refreshes it every 30 s off the UI thread.
//!
//! The tab itself lives in `spidair-tui`; this crate knows nothing about the screen. It is off unless the `homelab`
//! settings block says `enabled`, and a Prometheus that cannot be reached is a [`Status::Error`], not a failure.
//!
//! - [`HomelabSettings`]: the `homelab` block (`enabled`, `url`, `refreshSecs`); no URL means not configured.
//! - [`queries`]: every `PromQL` string the snapshot runs.
//! - [`PromClient`] / [`fetch`]: one round of queries, with a 3 s timeout each.
//! - [`Feed`]: the worker thread and its `latest` / `refresh_now` for the UI.

pub mod feed;
pub mod prom;
pub mod queries;
pub mod settings;
pub mod snapshot;

pub use feed::{Feed, Status};
pub use prom::{Alert, Labels, PromClient, PromError, Sample, TIMEOUT};
pub use settings::HomelabSettings;
pub use snapshot::{
    AlertGroup, FAILED, FAILED_WINDOW, Gpu, Node, NodeState, PodIssue, PvcUsage, Snapshot, Usage, fetch, fetch_at,
};
