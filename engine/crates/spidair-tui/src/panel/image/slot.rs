//! Latest-frame-wins hand-off to a worker thread. One pending job slot (a new job replaces a job the worker has not
//! started) and one ready slot (a finished result replaces an unread one). Nothing queues: a burst of frames costs the
//! worker at most one decode of the newest, and the UI side only ever takes a finished result without blocking.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError};

struct State<J, R> {
    pending: Option<J>,
    done: Option<R>,
    closed: bool,
}

/// The shared slots; the worker thread holds the other `Arc`.
pub(super) struct Slot<J, R> {
    state: Mutex<State<J, R>>,
    wake: Condvar,
}

impl<J: Send + 'static, R: Send + 'static> Slot<J, R> {
    /// Starts the worker thread: it runs `work` on each job it takes and keeps each finished result for [`Slot::take`]
    /// (a newer result replaces an unread one). The thread ends with [`Slot::close`].
    pub(super) fn spawn(work: impl Fn(&J) -> Option<R> + Send + 'static) -> Arc<Self> {
        let slot = Arc::new(Self {
            state: Mutex::new(State {
                pending: None,
                done: None,
                closed: false,
            }),
            wake: Condvar::new(),
        });
        let worker = Arc::clone(&slot);
        std::thread::spawn(move || worker.run(&work));
        slot
    }

    /// Replaces the pending job with `job` and wakes the worker.
    pub(super) fn submit(&self, job: J) {
        self.lock().pending = Some(job);
        self.wake.notify_one();
    }

    /// Takes the finished result without blocking; `None` when there is none or the worker holds the lock.
    pub(super) fn take(&self) -> Option<R> {
        match self.state.try_lock() {
            Ok(mut st) => st.done.take(),
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner().done.take(),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// Ends the worker after its current job.
    pub(super) fn close(&self) {
        self.lock().closed = true;
        self.wake.notify_all();
    }

    fn run(&self, work: &impl Fn(&J) -> Option<R>) {
        while let Some(job) = self.next_job() {
            let result = work(&job);
            let mut st = self.lock();
            if st.closed {
                return;
            }
            // A finished result is kept even when a newer job is already waiting: that job replaces it once it
            // finishes. Dropping it while a newer job waits starved the view whenever frames arrive about as fast
            // as they decode: each result was superseded, so nothing was ever drawn.
            if result.is_some() {
                st.done = result;
            }
        }
    }

    /// Waits for a pending job; `None` once the slot is closed.
    fn next_job(&self) -> Option<J> {
        let mut st = self.lock();
        loop {
            if st.closed {
                return None;
            }
            if let Some(job) = st.pending.take() {
                return Some(job);
            }
            st = self.wake.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<J, R>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;

    fn wait_for<R: Send + 'static, J: Send + 'static>(slot: &Slot<J, R>) -> Option<R> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(r) = slot.take() {
                return Some(r);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        None
    }

    #[test]
    fn burst_keeps_only_the_newest_job() {
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let gate_rx = Mutex::new(gate_rx);
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (seen_tx, seen_rx) = mpsc::channel::<u32>();
        let slot = Slot::spawn(move |job: &u32| {
            // The first job blocks until released, so the burst lands while the worker is busy.
            if *job == 0 {
                let _ = started_tx.send(());
                let _ = gate_rx.lock().unwrap_or_else(PoisonError::into_inner).recv();
            }
            let _ = seen_tx.send(*job);
            Some(*job)
        });
        slot.submit(0);
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the worker took job 0");
        for n in 1..=10 {
            slot.submit(n);
        }
        gate_tx.send(()).expect("worker alive");
        // Job 0 finishes first and may be read before job 10 is done; the newest result is the one that ends up read.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut last = None;
        while last != Some(10) && Instant::now() < deadline {
            last = wait_for(&slot).or(last);
        }
        assert_eq!(last, Some(10));
        let processed: Vec<u32> = seen_rx.try_iter().collect();
        assert_eq!(processed, vec![0, 10], "frames 1..9 were stale and never decoded");
        slot.close();
    }

    #[test]
    fn a_stream_as_fast_as_the_work_still_yields_results() {
        // Each job takes 20 ms and a new one arrives every 5 ms: the worker is always behind. Every finished result
        // used to be superseded by the next job, so nothing was ever read.
        let slot = Slot::spawn(|job: &u32| {
            std::thread::sleep(Duration::from_millis(20));
            Some(*job)
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut newest = None;
        let mut next = 0_u32;
        while newest.is_none() && Instant::now() < deadline {
            slot.submit(next);
            next += 1;
            std::thread::sleep(Duration::from_millis(5));
            newest = slot.take().or(newest);
        }
        assert!(
            newest.is_some(),
            "no result read while frames came faster than they were worked"
        );
        slot.close();
    }

    #[test]
    fn failed_work_keeps_the_previous_result() {
        let (started_tx, started_rx) = mpsc::channel::<u32>();
        let slot = Slot::spawn(move |job: &u32| {
            let _ = started_tx.send(*job);
            (*job == 1).then_some(10)
        });
        // Jobs 2 and 3 fail. A job that started means the one before it is finished, so job 1's result is left unread
        // while job 2 runs to its end.
        for job in 1..=3 {
            slot.submit(job);
            assert_eq!(started_rx.recv_timeout(Duration::from_secs(5)), Ok(job));
        }
        assert_eq!(wait_for(&slot), Some(10));
        slot.close();
    }

    #[test]
    fn take_never_blocks_while_locked() {
        let slot = Slot::<u32, u32>::spawn(|job| Some(*job));
        let guard = slot.state.lock().expect("lock");
        assert!(slot.take().is_none(), "a held lock is reported as nothing ready");
        drop(guard);
        slot.close();
    }

    #[test]
    fn close_stops_the_worker() {
        let slot = Slot::spawn(|job: &u32| Some(*job));
        slot.close();
        slot.submit(1);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(slot.take(), None);
    }
}
