//! A call's job says that its runs are at work. A subagent that ended its reply while its job runs is given up after 30
//! silent minutes (see `child`): a bash job is heard through the lines it prints, a job of runs through this. The line
//! starts that time again at every level above.

use std::future::Future;
use std::sync::{Mutex, PoisonError};

use spidair_types::JobProgress;
use tokio::sync::mpsc;

use crate::model::RunId;
use crate::tree::Registry;

/// Runs `work`, the wait for the runs `ids`, and sends the job a line each time one of their children was heard from
/// (see `ChildEvent::Heard`, at most once a minute each): the first of them that works, and what it does.
pub(crate) async fn reporting<T>(
    registry: &Registry,
    ids: &Mutex<Vec<RunId>>,
    lines: mpsc::UnboundedSender<JobProgress>,
    work: impl Future<Output = T>,
) -> T {
    // Read each time: a chain launches its steps one after the other.
    let ids = || ids.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let heard = || ids().iter().map(|id| registry.heard(id)).sum::<u64>();
    let mut changes = registry.subscribe();
    let mut before = heard();
    let mut work = std::pin::pin!(work);
    loop {
        tokio::select! {
            out = &mut work => return out,
            Ok(()) = changes.changed() => {
                let now = heard();
                if now > before {
                    before = now;
                    let working = ids().iter().filter_map(|id| registry.get(id)).find(|node| !node.status.is_final());
                    let line = working.map_or_else(String::new, |node| format!("{}: {}", node.id, node.activity));
                    let _ = lines.send(JobProgress::LastLine(line));
                }
            }
        }
    }
}
