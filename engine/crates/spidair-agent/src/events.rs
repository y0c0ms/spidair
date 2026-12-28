//! Event subscriptions and the flush barrier.
//!
//! The agent sends each event to every subscriber over its own unbounded channel. Before the agent compacts its
//! conversation (automatically when a run ends over the threshold, or by [`crate::Agent::compact`]) it flushes:
//! it queues a barrier behind the events already emitted, and waits until every subscriber has pulled the barrier.
//! A subscriber pulls it inside [`AgentEvents::recv`] / [`AgentEvents::try_recv`], so the events before it have
//! been handed to the caller and the caller has finished with them before it asks for the next one. A subscriber
//! that was dropped does not block the flush.
//!
//! The barrier waits for consumers that poll. Any consumer holding a subscription must keep polling it while the
//! agent runs (the app select loop and the RPC saver already do), or compaction waits for it.

pub use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::{mpsc, oneshot};

use spidair_types::AgentEvent;

/// What travels on a subscriber's channel: an event, or a barrier to acknowledge.
pub(crate) enum Envelope {
    Event(AgentEvent),
    /// Fired when the subscriber pulls it; the events queued before it have been handed out.
    Barrier(oneshot::Sender<()>),
}

/// A subscription to the agent's events, from [`crate::Agent::subscribe`]. Every subscriber gets every event
/// emitted after it subscribed.
pub struct AgentEvents {
    rx: mpsc::UnboundedReceiver<Envelope>,
}

impl AgentEvents {
    pub(crate) fn new(rx: mpsc::UnboundedReceiver<Envelope>) -> Self {
        Self { rx }
    }

    /// The next event, or `None` once the agent dropped this subscription's sender. Cancel safe.
    pub async fn recv(&mut self) -> Option<AgentEvent> {
        loop {
            match self.rx.recv().await? {
                Envelope::Event(event) => return Some(event),
                Envelope::Barrier(ack) => {
                    let _ = ack.send(());
                }
            }
        }
    }

    /// The next event that is already queued, without waiting.
    pub fn try_recv(&mut self) -> Result<AgentEvent, TryRecvError> {
        loop {
            match self.rx.try_recv()? {
                Envelope::Event(event) => return Ok(event),
                Envelope::Barrier(ack) => {
                    let _ = ack.send(());
                }
            }
        }
    }
}
