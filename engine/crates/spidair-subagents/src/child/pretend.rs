//! A child of the race tests: a task of the exploration in place of a process (see `spidair_testkit::race`). It speaks the
//! part of the protocol the runner's decisions depend on: it works on one prompt at a time and refuses a second, takes
//! steers while it works, and exits when its stdin closes. A steer it has not read when its work ends holds that end back, as
//! the reader of a real child does; one that comes after the reported end is not worked on, as the run is stopped then.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};

use spidair_testkit::race;

use super::*;

/// A prompt that makes the child ask its supervisor something and settle.
pub(crate) const ASK: &str = "ask";
/// A prompt the child works on until it is aborted, steered or stopped.
pub(crate) const HANG: &str = "hang";

/// A pid no system gives out: nothing here may signal a real process.
const NO_PID: u32 = 0x7fff_fff0;

/// What a pretended child was told, and whether it lives.
#[derive(Default)]
pub(crate) struct Seen {
    /// The run it was started for.
    pub(crate) run: String,
    alive: AtomicBool,
    /// Another child of the same run was alive when it was started.
    pub(crate) second: bool,
    lines: Mutex<Vec<Value>>,
}

impl Seen {
    pub(crate) fn alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// The commands of type `kind` the child has read, in order.
    pub(crate) fn told(&self, kind: &str) -> Vec<Value> {
        let lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        lines.iter().filter(|line| line["type"] == kind).cloned().collect()
    }
}

thread_local! {
    /// The children of the schedule that runs now: an exploration runs on one thread.
    static CHILDREN: RefCell<Vec<Arc<Seen>>> = const { RefCell::new(Vec::new()) };
}

/// Forgets the children of the schedule before.
pub(crate) fn forget_children() {
    CHILDREN.with_borrow_mut(Vec::clear);
}

/// The children started for `run` so far.
pub(crate) fn children_of(run: &str) -> Vec<Arc<Seen>> {
    CHILDREN.with_borrow(|all| all.iter().filter(|child| child.run == run).cloned().collect())
}

/// Starts a pretended child for `cmd`, which keeps `place` until it has exited.
pub(super) fn child(
    cmd: &ChildCommand,
    place: Option<OwnedSemaphorePermit>,
) -> (Child, mpsc::UnboundedReceiver<ChildEvent>) {
    let run = cmd.env.iter().rev().find(|(name, _)| name == crate::settings::RUN_ENV);
    let seen = Arc::new(Seen {
        run: run.map(|(_, id)| id.clone()).unwrap_or_default(),
        alive: AtomicBool::new(true),
        second: run.is_some_and(|(_, id)| children_of(id).iter().any(|child| child.alive())),
        ..Seen::default()
    });
    CHILDREN.with_borrow_mut(|all| all.push(Arc::clone(&seen)));
    // Its session file, which a real child writes with its first model call: a revival resumes from it.
    let session = cmd.args.iter().skip_while(|arg| *arg != "--session").nth(1);
    if let Some(session) = session {
        let _ = std::fs::write(session, "");
    }
    let (commands, lines) = mpsc::unbounded_channel();
    let (exit_tx, exit) = watch::channel(None);
    let (events, rx) = mpsc::unbounded_channel();
    let (kill, _) = oneshot::channel();
    let turn: Arc<Mutex<Turn>> = Arc::default();
    let shared = Arc::clone(&turn);
    race::spawn(async move {
        serve(lines, &events, &seen, &shared).await;
        seen.alive.store(false, Ordering::SeqCst);
        drop(place);
        exit_tx.send_replace(Some(Some(0)));
        let _ = events.send(ChildEvent::Exited {
            code: Some(0),
            stderr_tail: String::new(),
        });
    });
    let child = Child {
        commands: Mutex::new(Some(commands)),
        pid: NO_PID,
        exit,
        tree: Arc::new(Mutex::new(ProcessTree::assign(None))),
        _kill: kill,
        turn,
        interrupt: mpsc::unbounded_channel().0,
    };
    (child, rx)
}

/// A steer as it was written before: nobody asks whether the child still works, and nobody waits for it to be read.
pub(crate) fn steer_unseen(child: &Child, text: &str) -> Result<()> {
    child.send(&json!({"type": "prompt", "id": STEER_ID, "message": text}))
}

/// Reads commands until stdin closes.
async fn serve(
    mut lines: mpsc::UnboundedReceiver<String>,
    events: &mpsc::UnboundedSender<ChildEvent>,
    seen: &Seen,
    turn: &Mutex<Turn>,
) {
    let read = |line: String| {
        let line: Value = serde_json::from_str(&line).unwrap_or_default();
        seen.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(line.clone());
        line
    };
    while let Some(line) = lines.recv().await {
        let line = read(line);
        if line["type"] != "prompt" || (line["id"] == STEER_ID && lock(turn).ended) {
            continue;
        }
        let mut text = line["message"].as_str().unwrap_or_default().to_owned();
        if line["id"] == STEER_ID {
            read_steer(turn);
        }
        let hangs = text == HANG;
        let _ = events.send(ChildEvent::Answered);
        if text == ASK {
            let _ = events.send(ChildEvent::Question("which one?".into()));
        }
        // The work on the prompt: a few steps, or a few commands when it hangs. An abort ends it.
        let (mut refused, mut aborted) = (false, false);
        for _ in 0..3 {
            race::pause().await;
            let next = if hangs {
                lines.recv().await
            } else {
                lines.try_recv().ok()
            };
            let Some(next) = next.map(&read) else { continue };
            match next["type"].as_str() {
                Some("prompt") if next["id"] == STEER_ID => {
                    read_steer(turn);
                    text = format!("steered: {}", next["message"].as_str().unwrap_or_default());
                }
                Some("prompt") => refused = true,
                Some("abort") => {
                    aborted = true;
                    break;
                }
                _ => {}
            }
        }
        {
            let mut turn = lock(turn);
            if turn.steers > 0 && !aborted {
                continue;
            }
            turn.end();
        }
        let _ = events.send(ChildEvent::Idle {
            text: if refused { "already processing".into() } else { text },
            is_error: refused,
        });
    }
}

fn read_steer(turn: &Mutex<Turn>) {
    let mut turn = lock(turn);
    turn.steers = turn.steers.saturating_sub(1);
}
