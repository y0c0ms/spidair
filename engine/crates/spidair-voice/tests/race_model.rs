//! Race model of the playback generation check-then-act (design 5.2; VM-39, VM-40; F15), by randomised schedules
//! (shuttle, as in spidair's restart race). Each queue writes its log step inside its own critical section, so the log
//! order is the order of the operations. The real `Playback` checks the generation and queues under one lock; a naive
//! queue that checks the generation under one lock and pushes under another is the negative control: exploration must
//! find a schedule where a sentence is queued after the stop. Invariant: nothing is queued after a stop, and nothing
//! queued before a stop is played after it.

use std::sync::Arc;

use shuttle::sync::Mutex as ShuttleMutex;
use shuttle::thread;
use spidair_voice::playback::{Accepted, Generation, Playback};

/// One step of the log.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    Enqueued(u64, String),
    Stopped,
    Played(u64, String),
}

type Log = ShuttleMutex<Vec<Step>>;

/// The queue under test, as the answer, the stop key and the player call it.
trait Queue: Send + Sync + 'static {
    fn begin(&self) -> u64;
    fn enqueue(&self, log: &Log, generation: u64, sentence: &str);
    fn stop(&self, log: &Log);
    fn next(&self, log: &Log);
}

/// The real playback: one lock for the generation and the queue, the log written inside it.
struct Real(ShuttleMutex<Playback>);

impl Queue for Real {
    fn begin(&self) -> u64 {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .begin_answer()
            .0
    }
    fn enqueue(&self, log: &Log, generation: u64, sentence: &str) {
        let mut play = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if play.enqueue(Generation(generation), sentence) == Accepted::Queued {
            log.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(Step::Enqueued(generation, sentence.to_owned()));
        }
    }
    fn stop(&self, log: &Log) {
        let mut play = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        play.stop();
        log.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Step::Stopped);
    }
    fn next(&self, log: &Log) {
        let mut play = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((g, s)) = play.next_sentence() {
            log.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(Step::Played(g.0, s));
        }
    }
}

/// The naive shape (the negative control): the generation is checked under one lock and the sentence pushed under
/// another, so a stop can come between the check and the push.
struct Naive {
    generation: ShuttleMutex<u64>,
    queue: ShuttleMutex<Vec<(u64, String)>>,
}

impl Queue for Naive {
    fn begin(&self) -> u64 {
        let mut g = self
            .generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *g += 1;
        self.queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        *g
    }
    fn enqueue(&self, log: &Log, generation: u64, sentence: &str) {
        let current = *self
            .generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if current != generation {
            return;
        }
        let mut queue = self.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        queue.push((generation, sentence.to_owned()));
        log.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Step::Enqueued(generation, sentence.to_owned()));
    }
    fn stop(&self, log: &Log) {
        let mut g = self
            .generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *g += 1;
        let mut queue = self.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        queue.clear();
        log.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Step::Stopped);
    }
    fn next(&self, log: &Log) {
        let mut queue = self.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !queue.is_empty() {
            let (g, s) = queue.remove(0);
            log.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(Step::Played(g, s));
        }
    }
}

/// An answer of two sentences, a stop and a player, in parallel; then the log is checked.
fn scenario<Q: Queue>(queue: &Arc<Q>) {
    let generation = queue.begin();
    let log: Arc<Log> = Arc::new(ShuttleMutex::new(Vec::new()));
    let synth = {
        let (queue, log) = (Arc::clone(queue), Arc::clone(&log));
        thread::spawn(move || {
            for sentence in ["one.", "two."] {
                queue.enqueue(&log, generation, sentence);
            }
        })
    };
    let stopper = {
        let (queue, log) = (Arc::clone(queue), Arc::clone(&log));
        thread::spawn(move || queue.stop(&log))
    };
    let player = {
        let (queue, log) = (Arc::clone(queue), Arc::clone(&log));
        thread::spawn(move || {
            for _ in 0..3 {
                queue.next(&log);
            }
        })
    };
    synth.join().unwrap_or_else(|_| panic!("a thread panicked"));
    stopper.join().unwrap_or_else(|_| panic!("a thread panicked"));
    player.join().unwrap_or_else(|_| panic!("a thread panicked"));
    let steps = log.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    check_log(&steps);
}

/// No sentence is queued after the stop, and every played sentence was queued and not dropped by a stop.
fn check_log(steps: &[Step]) {
    let stop = steps.iter().position(|s| *s == Step::Stopped);
    if let Some(stop) = stop {
        assert!(
            !steps[stop..].iter().any(|s| matches!(s, Step::Enqueued(..))),
            "audio of a stopped generation was queued: {steps:?}"
        );
    }
    for (at, step) in steps.iter().enumerate() {
        let Step::Played(g, s) = step else { continue };
        let queued = steps[..at]
            .iter()
            .rposition(|e| matches!(e, Step::Enqueued(eg, es) if eg == g && es == s));
        let Some(enq) = queued else {
            panic!("played without a queue entry: {steps:?}");
        };
        assert!(
            !steps[enq..at].contains(&Step::Stopped),
            "audio of a stopped generation played: {steps:?}"
        );
    }
}

fn schedules() -> usize {
    std::env::var("SPIDAIR_VOICE_SCHEDULES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000)
}

#[test]
fn race_playback_generation_check_then_act_holds_for_the_real_queue() {
    shuttle::check_random(
        || {
            scenario(&Arc::new(Real(ShuttleMutex::new(Playback::new()))));
        },
        schedules(),
    );
}

#[test]
#[should_panic(expected = "audio of a stopped generation")]
fn race_the_naive_check_then_act_is_found_by_exploration() {
    shuttle::check_random(
        || {
            scenario(&Arc::new(Naive {
                generation: ShuttleMutex::new(0),
                queue: ShuttleMutex::new(Vec::new()),
            }));
        },
        schedules(),
    );
}
