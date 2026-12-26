//! The one connection of a server: made by the first call that needs it, shared by the calls after it, and replaced when it
//! is gone. Each connection has a number, so whoever finds one broken ends that one and not the one that took its place.

use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::Mutex;

/// The place of a server's connection `S`. Held while a connection is made, so callers that need one wait for the same.
pub(crate) struct Connection<S> {
    pub(crate) place: Mutex<Option<(u64, S)>>,
    next: AtomicU64,
}

impl<S> Connection<S> {
    pub(crate) fn none() -> Self {
        Self {
            place: Mutex::new(None),
            next: AtomicU64::new(0),
        }
    }

    /// What `reach` takes of the live connection, with its number. `connect` makes one when there is none. `allowed` is
    /// asked once the place is held: a server turned off while the caller waited for it is not connected again.
    pub(crate) async fn reach<T, E>(
        &self,
        allowed: impl FnOnce() -> Result<(), E>,
        connect: impl Future<Output = Result<S, E>>,
        reach: impl FnOnce(&S) -> T,
    ) -> Result<(u64, T), E> {
        let mut place = self.place.lock().await;
        allowed()?;
        if let Some((number, live)) = place.as_ref() {
            return Ok((*number, reach(live)));
        }
        let made = connect.await?;
        let reached = reach(&made);
        let number = self.next.fetch_add(1, Ordering::SeqCst);
        *place = Some((number, made));
        Ok((number, reached))
    }

    /// Ends connection `number`. One that took its place meanwhile (a reconnect, another call's) stays.
    pub(crate) async fn end(&self, number: u64) {
        self.place.lock().await.take_if(|(current, _)| *current == number);
    }

    /// Ends the connection, whichever it is, when `decide` says so. It is asked while the place is held, so what it stores is
    /// seen by the next caller of [`Connection::reach`].
    pub(crate) async fn end_if(&self, decide: impl FnOnce() -> bool) {
        let mut place = self.place.lock().await;
        if decide() {
            place.take();
        }
    }

    /// Whether a connection is up right now (not while one is being made).
    pub(crate) fn is_up(&self) -> bool {
        self.place.try_lock().is_ok_and(|place| place.is_some())
    }
}

#[cfg(test)]
mod race;
