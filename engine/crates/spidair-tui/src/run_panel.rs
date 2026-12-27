//! Subagent runs in interactive mode: the run panel shows the registry's run tree.

use std::sync::Arc;

use crate::app::UiRequest;
use spidair_subagents::tree::Registry;
use spidair_subagents::{RunNode, RunStatus};
use tokio::sync::{mpsc::UnboundedSender, oneshot};
use tokio::time::{Duration, Instant, sleep_until};

/// While a run is active the panel gets the runs again this often: its elapsed times are as of the last ones sent.
const REFRESH: Duration = Duration::from_secs(1);

/// Sends the run panel the registry's runs: once at the start, after every change that changes them, and every
/// [`REFRESH`] while a run is active. Ends when `stop` fires or the UI is gone.
pub async fn show_until_stopped(
    registry: Arc<Registry>,
    ui: UnboundedSender<UiRequest>,
    mut stop: oneshot::Receiver<()>,
) {
    // Subscribed before the first snapshot, so no change between them is missed.
    let mut bumps = registry.subscribe();
    let mut shown: Option<Vec<RunNode>> = None;
    let mut sent_at = Instant::now();
    loop {
        let runs = registry.snapshot();
        let active = any_active(&runs);
        if shown.as_ref() != Some(&runs) || (active && sent_at.elapsed() >= REFRESH) {
            if ui.send(UiRequest::SetRuns(runs.clone())).is_err() {
                break;
            }
            shown = Some(runs);
            sent_at = Instant::now();
        }
        tokio::select! {
            biased;
            _ = &mut stop => break,
            changed = bumps.changed() => {
                if changed.is_err() {
                    break;
                }
            }
            // Disabled while no run is active.
            () = sleep_until(sent_at + REFRESH), if active => {}
        }
    }
}

/// Whether a run in `runs` or under them is queued, running or waiting for a reply.
fn any_active(runs: &[RunNode]) -> bool {
    runs.iter().any(|run| {
        matches!(run.status, RunStatus::Queued | RunStatus::Running | RunStatus::Waiting) || any_active(&run.children)
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use spidair_subagents::RunStatus;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;

    /// The runs of the next `SetRuns`; a stall fails the test.
    async fn next_runs(requests: &mut UnboundedReceiver<UiRequest>) -> Vec<RunNode> {
        let request = tokio::time::timeout(Duration::from_secs(5), requests.recv())
            .await
            .expect("no runs sent")
            .expect("the sender ended");
        let UiRequest::SetRuns(runs) = request else {
            panic!("not SetRuns")
        };
        runs
    }

    #[tokio::test]
    async fn sends_the_runs_at_start_and_on_each_change_that_changes_them() {
        let dir = tempfile::tempdir().unwrap();
        let registry = Registry::new(dir.path().join("runs"));
        let (ui, mut requests) = unbounded_channel();
        let (stop, stopped) = oneshot::channel();
        let showing = tokio::spawn(show_until_stopped(Arc::clone(&registry), ui, stopped));

        assert!(next_runs(&mut requests).await.is_empty(), "no runs at start");

        let id = registry
            .add(None, "delegate", "look", 1, PathBuf::from("/w"), None, None, false)
            .unwrap()
            .id;
        let runs = next_runs(&mut requests).await;
        assert_eq!(runs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [id.as_str()]);
        assert_eq!(runs[0].status, RunStatus::Queued);

        // A change that leaves the runs as they were sends nothing.
        registry.set_status(&id, RunStatus::Queued).unwrap();
        let quiet = tokio::time::timeout(Duration::from_millis(200), requests.recv()).await;
        assert!(quiet.is_err(), "unchanged runs were sent");
        registry.set_status(&id, RunStatus::Running).unwrap();
        assert_eq!(next_runs(&mut requests).await[0].status, RunStatus::Running);

        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), showing)
            .await
            .expect("the relay did not stop")
            .unwrap();
    }

    #[tokio::test]
    async fn resends_active_runs_each_second_until_none_is_active() {
        let dir = tempfile::tempdir().unwrap();
        let registry = Registry::new(dir.path().join("runs"));
        let (ui, mut requests) = unbounded_channel();
        let (stop, stopped) = oneshot::channel();
        let showing = tokio::spawn(show_until_stopped(Arc::clone(&registry), ui, stopped));

        let id = registry
            .add(None, "delegate", "look", 1, PathBuf::from("/w"), None, None, false)
            .unwrap()
            .id;
        let first = next_runs(&mut requests).await;
        // Nothing changes, but the run is queued: its elapsed time is sent again about a second later.
        let waited_from = std::time::Instant::now();
        let again = next_runs(&mut requests).await;
        let waited = waited_from.elapsed();
        assert_eq!(again, first);
        assert!(
            waited >= Duration::from_millis(900) && waited < Duration::from_secs(3),
            "resent after {waited:?}"
        );

        // Once the run is done nothing is active: no more sends without a change.
        registry.set_status(&id, RunStatus::Done).unwrap();
        assert_eq!(next_runs(&mut requests).await[0].status, RunStatus::Done);
        let quiet = tokio::time::timeout(Duration::from_millis(1500), requests.recv()).await;
        assert!(quiet.is_err(), "a finished run was sent again");

        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), showing)
            .await
            .expect("the relay did not stop")
            .unwrap();
    }
}
