//! The playback queue of the rig, by generation (design 5.2, VM-39, VM-40, F15). A sentence is queued under its generation
//! id; `stop` drops that generation and refuses any later sentence of it. The probe's tone is a lane of its own, not a
//! generation: no `stop` drops it (review finding 7). The check of the generation and the push of the samples happen under
//! one lock: a late sentence that arrives after a stop is refused, never played (the loom model below checks that
//! interleaving).

#[cfg(loom)]
use loom::sync::Mutex;
#[cfg(not(loom))]
use std::sync::Mutex;

use std::collections::VecDeque;
use std::ops::DerefMut;

/// Which lane a queued chunk is in: a sentence of a generation, or the probe's tone (which no stop drops).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lane {
    Sentence(u64),
    Probe,
}

/// One queued chunk, with the samples already played.
#[derive(Debug)]
struct Chunk {
    lane: Lane,
    samples: Vec<f32>,
    pos: usize,
}

#[derive(Debug, Default)]
struct Inner {
    /// The lowest generation still accepted: a stop of `g` raises it to `g + 1`.
    floor: u64,
    /// Set by a stop of `u64::MAX`, which has no next generation: every later sentence is refused.
    closed: bool,
    chunks: VecDeque<Chunk>,
}

/// What one `take` gives: the samples, the generations whose last sentence ended within them, and the offset (in the
/// samples) where the probe's tone started, when it started within them.
#[derive(Debug, PartialEq)]
pub(crate) struct Taken {
    pub(crate) samples: Vec<f32>,
    pub(crate) done: Vec<u64>,
    pub(crate) probe_at: Option<usize>,
    /// The generation of the first sentence sample in these samples, if a sentence played in them (VM-51, VM-55).
    pub(crate) speaking: Option<u64>,
}

impl Taken {
    /// `n` samples of silence: nothing is taken from the queue.
    pub(crate) fn silence(n: usize) -> Self {
        Self {
            samples: vec![0.0; n],
            done: Vec::new(),
            probe_at: None,
            speaking: None,
        }
    }
}

/// What a `drop_all` dropped: the generations of the sentences, and whether the probe's tone was among them.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Dropped {
    pub(crate) generations: Vec<u64>,
    pub(crate) probe: bool,
}

/// The queue of the null sink: sentences in order, each under its generation, and the probe's tone.
#[derive(Debug, Default)]
pub(crate) struct PlayQueue {
    inner: Mutex<Inner>,
}

impl PlayQueue {
    /// An empty queue that accepts every generation.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> impl DerefMut<Target = Inner> + '_ {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Queues a sentence of `generation`. Returns false, and queues nothing, when the generation was stopped.
    pub(crate) fn enqueue(&self, generation: u64, samples: Vec<f32>) -> bool {
        let mut inner = self.lock();
        if inner.closed || generation < inner.floor {
            return false;
        }
        inner.chunks.push_back(Chunk {
            lane: Lane::Sentence(generation),
            samples,
            pos: 0,
        });
        true
    }

    /// Queues the probe's tone behind the sentences already queued. No stop drops it.
    pub(crate) fn enqueue_probe(&self, samples: Vec<f32>) {
        self.lock().chunks.push_back(Chunk {
            lane: Lane::Probe,
            samples,
            pos: 0,
        });
    }

    /// Drops generation `generation` and refuses it from now on. Returns whether any of its samples were still queued.
    pub(crate) fn stop(&self, generation: u64) -> bool {
        let mut inner = self.lock();
        match generation.checked_add(1) {
            Some(next) => inner.floor = inner.floor.max(next),
            None => inner.closed = true,
        }
        let before = inner.chunks.len();
        inner.chunks.retain(|c| c.lane != Lane::Sentence(generation));
        inner.chunks.len() != before
    }

    /// Takes the next `n` samples (silence where the queue runs short). Returns them, the generations whose last sentence
    /// ended within them, and where the probe's tone started within them.
    pub(crate) fn take(&self, n: usize) -> Taken {
        let mut inner = self.lock();
        let mut out = vec![0.0f32; n];
        let mut done = Vec::new();
        let mut probe_at = None;
        let mut speaking = None;
        let mut filled = 0;
        while filled < n {
            let Some(front) = inner.chunks.front_mut() else { break };
            if front.lane == Lane::Probe && front.pos == 0 && probe_at.is_none() {
                probe_at = Some(filled);
            }
            let take = (front.samples.len() - front.pos).min(n - filled);
            if let Lane::Sentence(generation) = front.lane
                && take > 0
            {
                speaking.get_or_insert(generation);
            }
            out[filled..filled + take].copy_from_slice(&front.samples[front.pos..front.pos + take]);
            front.pos += take;
            filled += take;
            if front.pos < front.samples.len() {
                break;
            }
            let lane = front.lane;
            inner.chunks.pop_front();
            if let Lane::Sentence(generation) = lane
                && !inner.chunks.iter().any(|c| c.lane == lane)
            {
                done.push(generation);
            }
        }
        Taken {
            samples: out,
            done,
            probe_at,
            speaking,
        }
    }

    /// Drops every queued chunk (a device lost in the middle of playback): the generations of the sentences and whether
    /// the probe's tone was queued.
    pub(crate) fn drop_all(&self) -> Dropped {
        let mut inner = self.lock();
        let probe = inner.chunks.iter().any(|c| c.lane == Lane::Probe);
        let mut generations: Vec<u64> = inner
            .chunks
            .iter()
            .filter_map(|c| match c.lane {
                Lane::Sentence(generation) => Some(generation),
                Lane::Probe => None,
            })
            .collect();
        generations.dedup();
        inner.chunks.clear();
        Dropped { generations, probe }
    }

    /// Whether samples of `generation` are still queued.
    #[cfg(test)]
    pub(crate) fn pending_of(&self, generation: u64) -> bool {
        self.lock().chunks.iter().any(|c| c.lane == Lane::Sentence(generation))
    }
}

#[cfg(test)]
mod tests {
    use super::PlayQueue;

    #[test]
    fn stop_after_play_drops_queue() {
        let q = PlayQueue::new();
        assert!(
            q.enqueue(1, vec![0.5; 100]),
            "a sentence of an open generation is queued"
        );
        assert!(q.stop(1), "stop reports the samples it dropped");
        assert!(!q.pending_of(1), "stop drops the queued sentences of its generation");
        let taken = q.take(50);
        assert!(
            taken.samples.iter().all(|s| *s == 0.0),
            "no sample of the stopped generation plays"
        );
        assert!(taken.done.is_empty(), "a stopped generation completes nothing");
    }

    #[test]
    fn late_sentence_after_stop_is_refused() {
        let q = PlayQueue::new();
        assert!(!q.stop(3), "nothing of generation 3 was queued");
        assert!(
            !q.enqueue(3, vec![0.9; 10]),
            "a late sentence of a stopped generation is refused (F15)"
        );
        assert!(!q.enqueue(2, vec![0.9; 10]), "an older generation stays refused");
        assert!(q.enqueue(4, vec![0.9; 10]), "a newer generation plays");
        let taken = q.take(10);
        assert!(taken.samples.iter().all(|s| (*s - 0.9).abs() < 1e-6));
        assert_eq!(
            taken.done,
            vec![4],
            "the newer generation completes when its last sample is taken"
        );
    }

    #[test]
    fn completion_waits_for_the_last_sentence_of_a_generation() {
        let q = PlayQueue::new();
        assert!(q.enqueue(5, vec![0.1; 4]));
        assert!(q.enqueue(5, vec![0.2; 4]));
        let taken = q.take(4);
        assert!(
            taken.done.is_empty(),
            "the first sentence ends, the generation does not"
        );
        let taken = q.take(4);
        assert_eq!(taken.done, vec![5]);
    }

    #[test]
    fn stop_of_u64_max_refuses_every_later_sentence() {
        let q = PlayQueue::new();
        assert!(!q.stop(u64::MAX), "nothing of generation u64::MAX was queued");
        assert!(
            !q.enqueue(u64::MAX, vec![0.5; 4]),
            "a sentence of the stopped generation u64::MAX is refused"
        );
        assert!(
            !q.enqueue(0, vec![0.5; 4]),
            "after a stop of u64::MAX no generation can be newer, so every sentence is refused"
        );
    }

    #[test]
    fn probe_tone_is_not_dropped_by_a_stop_and_starts_after_the_sentences() {
        let q = PlayQueue::new();
        assert!(q.enqueue(1, vec![0.5; 3]));
        q.enqueue_probe(vec![0.25; 4]);
        assert!(!q.stop(u64::MAX), "a stop of u64::MAX does not touch the probe lane");
        assert!(q.stop(1));
        let taken = q.take(2);
        assert_eq!(
            taken.probe_at,
            Some(0),
            "the sentence is gone, so the tone starts at once"
        );
        assert!(taken.samples.iter().all(|s| (*s - 0.25).abs() < 1e-6));
        let dropped = q.drop_all();
        assert!(dropped.generations.is_empty(), "no sentence is left");
        assert!(
            dropped.probe,
            "the rest of the tone is still queued, and drop_all reports it"
        );
    }

    #[test]
    fn probe_tone_reports_where_it_starts_behind_a_sentence() {
        let q = PlayQueue::new();
        assert!(q.enqueue(1, vec![0.5; 3]));
        q.enqueue_probe(vec![0.25; 4]);
        let taken = q.take(5);
        assert_eq!(
            taken.probe_at,
            Some(3),
            "the tone starts after the three samples of the sentence"
        );
        assert_eq!(taken.done, vec![1], "the sentence ends within the frame");
    }
}

#[cfg(all(test, loom))]
mod loom_tests {
    use super::PlayQueue;
    use loom::sync::{Arc, Mutex};
    use loom::thread;

    /// A late sentence (on another thread) races a stop: in every interleaving no sample of the stopped generation is
    /// left queued, so none can play.
    #[test]
    fn loom_stop_after_play_drops_queue() {
        loom::model(|| {
            let q = Arc::new(PlayQueue::new());
            let late = Arc::clone(&q);
            let stopper = Arc::clone(&q);
            let a = thread::spawn(move || {
                late.enqueue(1, vec![0.5; 4]);
            });
            let b = thread::spawn(move || {
                stopper.stop(1);
            });
            a.join().expect("the sentence thread ends");
            b.join().expect("the stop thread ends");
            assert!(!q.pending_of(1), "a sample of a stopped generation is still queued");
        });
    }

    /// The control: the same race with the generation check and the push under two separate locks (the mistake this
    /// module avoids). Loom must find the interleaving where a stop lands between them, so the model fails.
    #[test]
    #[should_panic(expected = "a sample of a stopped generation is still queued")]
    fn loom_split_check_then_push_is_caught() {
        loom::model(|| {
            let floor = Arc::new(Mutex::new(0u64));
            let queue = Arc::new(Mutex::new(Vec::<u64>::new()));
            let (late_floor, late_queue) = (Arc::clone(&floor), Arc::clone(&queue));
            let (stop_floor, stop_queue) = (Arc::clone(&floor), Arc::clone(&queue));
            let late = thread::spawn(move || {
                let open = *late_floor.lock().expect("the floor lock") <= 1;
                if open {
                    late_queue.lock().expect("the queue lock").push(1);
                }
            });
            let stop = thread::spawn(move || {
                *stop_floor.lock().expect("the floor lock") = 2;
                stop_queue.lock().expect("the queue lock").retain(|g| *g != 1);
            });
            late.join().expect("the late sentence ends");
            stop.join().expect("the stop ends");
            assert!(
                !queue.lock().expect("the queue lock").contains(&1),
                "a sample of a stopped generation is still queued"
            );
        });
    }
}
