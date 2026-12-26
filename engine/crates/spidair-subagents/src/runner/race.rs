//! Randomised schedules of the subagent runs, with `shuttle`: the runner itself runs (launch, driver, slot queue, reply,
//! revival, suspend, stop), with a scheduling point before each lock of a run and of the registry, and its waits on tokio's
//! semaphore and channels as they are (see `spidair_testkit::race`). Only the child process is pretended
//! (`child/pretend.rs`).
//!
//! What a run must keep, whatever comes at the same moment: one child at a time, no turn of it cut off by a second prompt, a
//! slot held only while it works, and an end that everybody who waits for it sees.

use spidair_testkit::race;

use super::*;
use crate::child::ChildCommand;
use crate::child::pretend::{ASK, HANG, Seen, children_of, forget_children, steer_unseen};
use crate::tool::{Remaining, allocation_of, launch_allocated};

thread_local! {
    /// The folder of a test's schedules. A schedule that deadlocks leaves its own behind; this one goes with the test's thread.
    static BASE: tempfile::TempDir = tempfile::tempdir().expect("a folder");
}

/// A runner with `slots` active-run slots, and its folder.
struct Rig {
    runner: Arc<Runner>,
    dir: tempfile::TempDir,
}

impl Rig {
    fn new(slots: usize) -> Self {
        forget_children();
        let dir = BASE.with(|base| tempfile::tempdir_in(base.path())).expect("a folder");
        let settings = Settings {
            max_active_runs: slots,
            child_command: vec!["pretended".into()],
            ..Settings::default()
        };
        let runner = Runner::with_timeout(
            settings,
            Vec::new(),
            dir.path().join("runs"),
            dir.path().to_path_buf(),
            0,
            None,
            None,
            None,
        );
        Self { runner, dir }
    }

    fn req(&self, task: &str) -> LaunchRequest {
        LaunchRequest {
            agent: None,
            task: task.into(),
            cwd: self.dir.path().to_path_buf(),
            worktree: false,
            model: None,
            thinking: None,
            budget: None,
        }
    }

    fn launch(&self, task: &str) -> RunId {
        self.runner.launch(self.req(task)).expect("a launch")
    }

    /// Runs `work` with the runner as a task of its own, from some moment on.
    fn beside<F>(&self, work: impl FnOnce(Arc<Runner>) -> F) -> shuttle::future::JoinHandle<F::Output>
    where
        F: Future<Output: Send + 'static> + Send + 'static,
    {
        let work = work(Arc::clone(&self.runner));
        race::spawn(async move {
            race::some_time(10).await;
            work.await
        })
    }

    fn reply(&self, id: &RunId, text: &'static str) -> shuttle::future::JoinHandle<Result<()>> {
        let id = id.clone();
        self.beside(|runner| async move { runner.reply(&id, text).await })
    }

    async fn segment(&self, id: &str) -> Segment {
        self.runner.wait(id).await.expect("a segment")
    }

    fn status(&self, id: &str) -> RunStatus {
        self.runner.registry.get(id).expect("the run").status
    }

    /// The engine quits: every run ends, no child is left, and no slot is held.
    async fn quit(&self, slots: usize) {
        self.runner.stop_all().await;
        race::quiet().await;
        let ids: Vec<RunId> = self.runner.lock().keys().cloned().collect();
        for id in ids {
            let status = self.status(&id);
            assert!(
                !matches!(status, RunStatus::Running | RunStatus::Queued),
                "a run is shown as {status:?} after the engine's exit"
            );
            assert!(
                children_of(&id).iter().all(|child| !child.alive()),
                "a child outlives the engine"
            );
        }
        let mut free = Vec::new();
        for _ in 0..slots {
            free.push(self.runner.budget.slot().await);
        }
    }
}

/// No child of run `id` was started while another one of it was alive.
fn one_child_at_a_time(id: &str) {
    let second = children_of(id).iter().any(|child| child.second);
    assert!(!second, "a second child was started on the session file of a live one");
}

// Two replies to one waiting run: the operator's in the Jobs tab and the agent's.

/// A reply, as the runner takes it or as it did before.
type Reply = fn(Arc<Runner>, RunId, &'static str) -> BoxFuture<'static, Result<()>>;

fn reply(runner: Arc<Runner>, id: RunId, text: &'static str) -> BoxFuture<'static, Result<()>> {
    Box::pin(async move { runner.reply(&id, text).await })
}

/// The reply as it was: what it knows of the run and of its budget is from before the wait for a slot.
fn reply_on_old_knowledge(runner: Arc<Runner>, id: RunId, text: &'static str) -> BoxFuture<'static, Result<()>> {
    Box::pin(async move {
        let run = runner.run(&id)?;
        let child = run.live().child.clone();
        let child = child.ok_or_else(|| Error::Child(format!("run {id} has ended")))?;
        let (left, spent) = runner.prompt_limits(&id)?;
        let slot = runner.budget.slot().await;
        let mut live = run.live();
        if live.ended {
            return Err(Error::Child(format!("run {id} has ended")));
        }
        live.slot = Some(slot);
        live.spent_at_prompt = spent;
        let _ = runner.registry.set_status(&id, RunStatus::Running);
        run.segment.send_replace(None);
        child.resume(&left, text)
    })
}

async fn two_replies(reply: Reply) {
    let rig = Rig::new(2);
    let asks = rig.launch(ASK);
    assert_eq!(rig.segment(&asks).await.status, RunStatus::Waiting);
    // Other runs have both slots, so the replies wait, and get one each.
    let busy = [rig.launch("work"), rig.launch("work")];
    let replies = ["this one", "that one"].map(|text| {
        let id = asks.clone();
        rig.beside(|runner| reply(runner, id, text))
    });
    let mut taken = 0;
    for reply in replies {
        // The second one is refused when the run has already ended with the first one's answer.
        taken += usize::from(reply.await.expect("a reply").is_ok());
    }
    assert!(taken >= 1, "nobody's reply was taken");
    let end = rig.segment(&asks).await;
    assert_eq!(end.status, RunStatus::Done, "the working run was cut off: {}", end.text);
    for id in &busy {
        rig.segment(id).await;
    }
    rig.quit(2).await;
}

#[test]
fn two_replies_to_a_waiting_run_leave_it_working() {
    race::explore(|| two_replies(reply));
}

#[test]
#[should_panic(expected = "the working run was cut off")]
fn a_reply_that_does_not_look_again_is_found_by_exploration() {
    race::find(|| two_replies(reply_on_old_knowledge));
}

/// Both replies are given a slot at the same moment: the one that comes second finds the run working and steers it.
#[test]
fn two_replies_given_a_slot_at_once_prompt_the_child_once() {
    race::explore(|| async {
        let rig = Rig::new(2);
        let id = rig.launch(ASK);
        rig.segment(&id).await;
        let held = [rig.runner.budget.slot().await, rig.runner.budget.slot().await];
        let replies = [rig.reply(&id, HANG), rig.reply(&id, HANG)];
        race::quiet().await;
        drop(held);
        for reply in replies {
            reply.await.expect("a reply").expect("the reply is taken");
        }
        race::quiet().await;
        let child = children_of(&id).pop().expect("a child");
        let (steers, prompts): (Vec<_>, Vec<_>) =
            child.told("prompt").into_iter().partition(|line| line["id"] == "steer");
        assert_eq!(prompts.len(), 2, "the task, and one of the replies");
        assert_eq!(steers.len(), 1, "the other reply");
        rig.quit(2).await;
    });
}

// The operator answers a run that is about to end.

/// A reply that was taken is worked on: the next end of the run is the end of that work.
async fn a_reply_as_the_run_ends(reply: Reply) {
    let rig = Rig::new(1);
    let id = rig.launch("work");
    let target = id.clone();
    let taken = rig
        .beside(|runner| reply(runner, target, "the answer"))
        .await
        .expect("a reply");
    // Before the run has a child a reply is refused, and its sender hears of it.
    if taken.is_ok() {
        let end = rig.segment(&id).await;
        assert!(end.text.ends_with("the answer"), "the answer was lost: {}", end.text);
    }
    rig.quit(1).await;
}

#[test]
fn a_reply_that_comes_as_the_run_ends_is_not_lost() {
    race::explore(|| a_reply_as_the_run_ends(reply));
}

/// The reply as it was: what it finds working is steered, whatever the child has said by then.
fn reply_that_steers_unseen(runner: Arc<Runner>, id: RunId, text: &'static str) -> BoxFuture<'static, Result<()>> {
    Box::pin(async move {
        let run = runner.run(&id)?;
        let found = run.found(&run.live());
        match found {
            Found::Working(Some(child)) => steer_unseen(&child, text),
            _ => runner.reply(&id, text).await,
        }
    })
}

#[test]
#[should_panic(expected = "the answer was lost")]
fn a_steer_nobody_waits_for_is_found_by_exploration() {
    race::find(|| a_reply_as_the_run_ends(reply_that_steers_unseen));
}

/// Two replies to a run that has finished, with one slot: the first revives it, and the second must not wait for the slot
/// that the revived run holds.
#[test]
fn a_second_reply_to_a_finished_run_does_not_wait_for_its_end() {
    race::explore(|| async {
        let rig = Rig::new(1);
        let id = rig.launch("work");
        assert_eq!(rig.segment(&id).await.status, RunStatus::Done);
        // The revived run hangs, so a reply that waited for its slot would never return.
        // One that finds the run still queued for its slot is refused.
        let mut taken = 0;
        for reply in [rig.reply(&id, HANG), rig.reply(&id, HANG)] {
            taken += usize::from(reply.await.expect("a reply").is_ok());
        }
        assert!(taken >= 1, "nobody's reply was taken");
        race::quiet().await;
        assert_eq!(rig.status(&id), RunStatus::Running, "the run works again");
        rig.quit(1).await;
    });
}

// The state a reply shows while it waits for a slot.

/// Two replies again, to a run that then works for long: it is shown as running, whoever of the two came first.
async fn shown_after_two_replies(second: Reply) {
    let rig = Rig::new(2);
    let id = rig.launch(ASK);
    rig.segment(&id).await;
    let target = id.clone();
    let replies = [rig.reply(&id, HANG), rig.beside(|runner| second(runner, target, HANG))];
    for reply in replies {
        reply.await.expect("a reply").expect("the reply is taken");
    }
    let works = rig.runner.run(&id).expect("the run").segment.borrow().is_none();
    let shown = rig.status(&id);
    assert!(works, "the run has the replies and does not end by itself");
    assert_eq!(shown, RunStatus::Running, "a working run is shown as {shown:?}");
    rig.quit(2).await;
}

#[test]
fn a_run_that_works_again_is_shown_as_running() {
    race::explore(|| shown_after_two_replies(reply));
}

/// The wait as it was: the status is changed whatever the run does by then, and put back to what it was before.
fn reply_that_marks_a_working_run(runner: Arc<Runner>, id: RunId, _: &'static str) -> BoxFuture<'static, Result<()>> {
    Box::pin(async move {
        let before = runner.registry.get(&id).expect("the run").status;
        runner.registry.set_status(&id, RunStatus::Queued)?;
        race::pause().await;
        if runner.registry.get(&id).is_some_and(|n| n.status == RunStatus::Queued) {
            runner.registry.set_status(&id, before)?;
        }
        Ok(())
    })
}

#[test]
#[should_panic(expected = "a working run is shown as")]
fn a_wait_that_marks_a_working_run_is_found_by_exploration() {
    race::find(|| shown_after_two_replies(reply_that_marks_a_working_run));
}

// A run suspended while it was queued, then revived.

/// A start that has asked for its slot.
type Start = fn(Arc<Runner>, RunId, SlotRequest) -> BoxFuture<'static, ()>;

/// A run waits for its first slot, is suspended (its launching call was aborted) and revived by a reply. Its first start,
/// which still stands in the slot queue, must not start a second child beside the revival's. `also` is one more start that
/// stands there.
async fn revived_from_the_queue(also: Option<Start>) {
    let rig = Rig::new(2);
    let busy = [rig.launch("work"), rig.launch("work")];
    let queued = rig.launch(HANG);
    if let Some(start) = also {
        let (id, slot) = (queued.clone(), rig.runner.budget.request_slot());
        race::spawn(start(Arc::clone(&rig.runner), id, slot));
    }
    rig.runner.suspend(&queued).await.expect("suspended");
    let reply = rig.reply(&queued, HANG);
    for id in &busy {
        rig.segment(id).await;
    }
    reply.await.expect("the reply").expect("the run is revived");
    race::quiet().await;
    one_child_at_a_time(&queued);
    rig.quit(2).await;
}

#[test]
fn a_run_revived_from_the_queue_gets_one_child() {
    race::explore(|| revived_from_the_queue(None));
}

/// A child of run `id` as starts made it before: with no place asked for on the session file (see [`Run::place`]).
async fn child_without_a_place(runner: &Runner, id: &str) -> Started {
    let cmd = ChildCommand {
        program: "pretended".into(),
        args: Vec::new(),
        env: vec![(RUN_ENV.to_owned(), id.to_owned())],
        cwd: runner.cwd.clone(),
    };
    let (child, rx) = Child::spawn(cmd, None).await.expect("a child");
    (Arc::new(child), rx)
}

/// The first start as it was: it only asks whether the run has ended, which a revival takes back.
fn start_unless_ended(runner: Arc<Runner>, id: RunId, slot: SlotRequest) -> BoxFuture<'static, ()> {
    Box::pin(async move {
        let _slot = slot.wait().await;
        let run = runner.run(&id).expect("the run");
        let ended = run.live().ended;
        if !ended {
            let _child = child_without_a_place(&runner, &id).await;
        }
    })
}

#[test]
#[should_panic(expected = "a second child was started")]
fn a_first_start_that_outlives_its_round_is_found_by_exploration() {
    race::find(|| revived_from_the_queue(Some(start_unless_ended)));
}

// A run that ends while a reply revives it: the child of the round before still has the session file.

/// A run is interrupted, so it is shown `interrupted` with a child that lives on. The engine suspends it, and while that child
/// is being stopped a reply comes. It has to wait: the end shown is the interrupt's, not the suspend's. Found by exploration in
/// a merge gate on 2026-12-24.
async fn revived_while_it_is_suspended(reply: Reply) {
    let rig = Rig::new(1);
    let id = rig.launch(HANG);
    race::quiet().await;
    rig.runner.interrupt(&id).await.expect("interrupted");
    assert_eq!(rig.segment(&id).await.status, RunStatus::Interrupted);
    let target = id.clone();
    let suspend = rig.beside(|runner| async move { runner.suspend(&target).await });
    let target = id.clone();
    let reply = rig.beside(|runner| reply(runner, target, HANG));
    let _ = reply.await.expect("a reply");
    suspend.await.expect("a suspend").expect("suspended");
    race::quiet().await;
    one_child_at_a_time(&id);
    // The end of the round before says nothing about the one the reply began.
    let works = rig.runner.run(&id).expect("the run").segment.borrow().is_none();
    let children = children_of(&id);
    assert_eq!(
        works,
        children.iter().any(|child| child.alive()),
        "a run without a child is shown as working, or the reverse"
    );
    rig.quit(1).await;
}

#[test]
fn a_reply_to_a_run_that_is_being_suspended_waits_for_its_child() {
    race::explore(|| revived_while_it_is_suspended(reply));
}

/// The revival as it was: "shown interrupted, and no child" was enough for a new child, and the child being stopped is no
/// longer the run's.
fn revive_what_is_shown_interrupted(
    runner: Arc<Runner>,
    id: RunId,
    text: &'static str,
) -> BoxFuture<'static, Result<()>> {
    Box::pin(async move {
        let run = runner.run(&id)?;
        let shown = run.segment.borrow().as_ref().map(|end| end.status);
        if shown != Some(RunStatus::Interrupted) || run.live().child.is_some() {
            return runner.reply(&id, text).await;
        }
        let _child = child_without_a_place(&runner, &id).await;
        Ok(())
    })
}

#[test]
#[should_panic(expected = "a second child was started")]
fn a_revival_that_believes_the_end_shown_is_found_by_exploration() {
    race::find(|| revived_while_it_is_suspended(revive_what_is_shown_interrupted));
}

/// The run is suspended as its first child starts, when the run does not know of the process yet, and revived. The suspend
/// returns when that process is gone, and only then may the revival start its own.
#[test]
fn a_run_revived_as_its_first_child_starts_gets_one_child() {
    race::explore(|| async {
        let rig = Rig::new(1);
        let id = rig.launch(HANG);
        race::some_time(10).await;
        rig.runner.suspend(&id).await.expect("suspended");
        assert!(
            children_of(&id).iter().all(|child| !child.alive()),
            "a suspended run still has a child"
        );
        rig.runner.reply(&id, HANG).await.expect("revived");
        race::quiet().await;
        one_child_at_a_time(&id);
        rig.quit(1).await;
    });
}

/// Two replies to a finished run wait for the only slot. The first revives it, and its child asks something, which frees the
/// slot: the second is the answer to that question, for the child there is, and not a revival.
#[test]
fn a_second_reply_to_a_revived_run_that_asks_goes_to_its_child() {
    race::explore(|| async {
        let rig = Rig::new(1);
        let id = rig.launch("work");
        assert_eq!(rig.segment(&id).await.status, RunStatus::Done);
        let busy = rig.launch("work");
        for reply in [rig.reply(&id, ASK), rig.reply(&id, ASK)] {
            let _ = reply.await.expect("a reply");
        }
        rig.segment(&busy).await;
        race::quiet().await;
        one_child_at_a_time(&id);
        rig.quit(1).await;
    });
}

/// The engine quits while a reply waits for the end of the run it revives: the run it takes up again is suspended too.
#[test]
fn a_run_revived_while_the_engine_quits_is_suspended_again() {
    race::explore(|| async {
        let rig = Rig::new(1);
        let id = rig.launch(ASK);
        rig.segment(&id).await;
        let target = id.clone();
        let suspend = rig.beside(|runner| async move { runner.suspend(&target).await });
        let reply = rig.reply(&id, HANG);
        race::some_time(20).await;
        rig.runner.stop_all().await;
        // Looked at before any other task runs: a reply that comes after the exit is not the exit's business.
        assert!(
            children_of(&id).iter().all(|child| !child.alive()),
            "the engine quits beside a child"
        );
        let _ = reply.await.expect("a reply");
        suspend.await.expect("a suspend").expect("suspended");
        one_child_at_a_time(&id);
        rig.quit(1).await;
    });
}

/// A reply that revives a finished run is overtaken: the run is suspended before its child starts, and another reply revives
/// it with a child that works on. Both replies return; one that waited for that child would be found as a deadlock.
#[test]
fn an_overtaken_revival_returns_while_the_newer_child_works() {
    race::explore(|| async {
        let rig = Rig::new(1);
        let id = rig.launch("work");
        rig.segment(&id).await;
        let first = rig.reply(&id, HANG);
        let target = id.clone();
        let suspend = rig.beside(|runner| async move { runner.suspend(&target).await });
        let second = rig.reply(&id, HANG);
        for reply in [first, second] {
            let _ = reply.await.expect("a reply");
        }
        suspend.await.expect("a suspend").expect("suspended");
        rig.quit(1).await;
    });
}

// The budget of a reply that waits for a slot.

fn tokens(max: u64) -> Limits {
    Limits {
        max_tokens: Some(max),
        ..Limits::NONE
    }
}

/// The parent changes the run's allocation while a reply to it waits for a slot, and once more: the child ends up with the
/// limit the registry shows.
async fn allocations_during_a_reply(reply: Reply) {
    let rig = Rig::new(1);
    let id = rig.launch(ASK);
    rig.runner.set_allocation(&id, tokens(1_000)).await.expect("allocated");
    rig.segment(&id).await;
    let target = id.clone();
    let reply = rig.beside(|runner| reply(runner, target, HANG));
    let changes = [2_000, 3_000].map(|max| {
        let id = id.clone();
        rig.beside(|runner| async move { runner.set_allocation(&id, tokens(max)).await })
    });
    reply.await.expect("the reply").expect("the reply is taken");
    for change in changes {
        change.await.expect("a change").expect("allocated");
    }
    race::quiet().await;
    let node = rig.runner.registry.get(&id).expect("the run");
    let shown = node.allocation.and_then(|a| a.max_tokens);
    let child: Arc<Seen> = children_of(&id).pop().expect("a child");
    let last = child.told("budget").last().and_then(|line| line["maxTokens"].as_u64());
    assert_eq!(last, shown, "the child works with another limit than the one shown");
    assert!(
        matches!(shown, Some(2_000 | 3_000)),
        "the run has one of the two new allocations: {shown:?}"
    );
    rig.quit(1).await;
}

#[test]
fn the_child_ends_up_with_the_allocation_the_registry_shows() {
    race::explore(|| allocations_during_a_reply(reply));
}

#[test]
#[should_panic(expected = "the child works with another limit than the one shown")]
fn a_limit_read_before_the_wait_is_found_by_exploration() {
    race::find(|| allocations_during_a_reply(reply_on_old_knowledge));
}

// The end of a run whose caller goes away.

/// Esc drops the call that suspends a run half a second later, wherever it is; then the engine quits. A run left half ended
/// would make that wait for ever, which the exploration reports as a deadlock.
async fn a_dropped_end(suspend: fn(Arc<Runner>, RunId) -> BoxFuture<'static, ()>) {
    let rig = Rig::new(1);
    let id = rig.launch(HANG);
    race::quiet().await;
    let target = id.clone();
    let call = rig.beside(|runner| suspend(runner, target));
    race::some_time(20).await;
    call.abort();
    let _ = call.await;
    rig.quit(1).await;
    assert_eq!(rig.status(&id), RunStatus::Interrupted);
}

#[test]
fn an_end_goes_through_when_its_caller_is_dropped() {
    race::explore(|| {
        a_dropped_end(|runner, id| {
            Box::pin(async move {
                let _ = runner.suspend(&id).await;
            })
        })
    });
}

/// The end as it was: all of it in the call, so a dropped call leaves the run ended for some and running for others.
fn suspend_within_the_call(runner: Arc<Runner>, id: RunId) -> BoxFuture<'static, ()> {
    Box::pin(async move {
        let run = runner.run(&id).expect("the run");
        let child = {
            let mut live = run.live();
            live.ended = true;
            live.child.take()
        };
        if let Some(child) = child {
            child.stop().await;
        }
        let mut live = run.live();
        let text = EXIT_TEXT.to_owned();
        write_segment(&runner.registry, &run, &mut live, &id, RunStatus::Interrupted, text);
        run.over.send_replace(live.round + 1);
    })
}

#[test]
#[should_panic(expected = "deadlock")]
fn an_end_that_lives_in_its_call_is_found_by_exploration() {
    race::find(|| a_dropped_end(suspend_within_the_call));
}

// A stop of a finished run that a reply revives.

/// The run is shown `queued` when it is stopped: it does not work afterwards, whether the stop came while the reply waited,
/// as it was given its slot, or once it had taken the run.
async fn stopped_while_queued(reply: Reply) {
    let rig = Rig::new(1);
    let id = rig.launch("work");
    rig.segment(&id).await;
    let target = id.clone();
    let reply = rig.beside(|runner| reply(runner, target, HANG));
    let target = id.clone();
    let stop = rig.beside(|runner| async move {
        let queued = runner.registry.get(&target).expect("the run").status == RunStatus::Queued;
        runner.stop(&target).await.expect("stopped");
        queued
    });
    let queued = stop.await.expect("a stop");
    let _ = reply.await.expect("a reply");
    race::quiet().await;
    if queued {
        assert!(
            children_of(&id).iter().all(|child| !child.alive()),
            "a run works after its stop"
        );
    }
    rig.quit(1).await;
}

#[test]
fn a_run_stopped_while_its_revival_is_queued_does_not_work() {
    race::explore(|| stopped_while_queued(reply));
}

/// The wait as it was: the run is shown `queued`, and a stop of it finds nothing to tell.
fn reply_that_no_stop_reaches(runner: Arc<Runner>, id: RunId, text: &'static str) -> BoxFuture<'static, Result<()>> {
    Box::pin(async move {
        runner.registry.set_status(&id, RunStatus::Queued)?;
        race::pause().await;
        runner.reply(&id, text).await
    })
}

#[test]
#[should_panic(expected = "a run works after its stop")]
fn a_wait_that_no_stop_reaches_is_found_by_exploration() {
    race::find(|| stopped_while_queued(reply_that_no_stop_reaches));
}

/// An interrupted run is stopped, and while its child is being stopped a reply comes: it waits for that end, and is
/// refused.
async fn replied_to_while_it_is_stopped(reply: Reply) {
    let rig = Rig::new(1);
    let id = rig.launch(HANG);
    race::quiet().await;
    rig.runner.interrupt(&id).await.expect("interrupted");
    rig.segment(&id).await;
    let target = id.clone();
    let stop = rig.beside(|runner| async move { runner.stop(&target).await });
    let target = id.clone();
    let reply = rig.beside(|runner| reply(runner, target, HANG));
    let _ = reply.await.expect("a reply");
    stop.await.expect("a stop").expect("stopped");
    race::quiet().await;
    one_child_at_a_time(&id);
    let works = rig.runner.run(&id).expect("the run").segment.borrow().is_none();
    assert_eq!(
        works,
        children_of(&id).iter().any(|child| child.alive()),
        "a run without a child is shown as working, or the reverse"
    );
    rig.quit(1).await;
}

#[test]
fn a_reply_to_a_run_that_is_being_stopped_waits_for_its_child() {
    race::explore(|| replied_to_while_it_is_stopped(reply));
}

#[test]
#[should_panic(expected = "a second child was started")]
fn a_revival_of_a_run_being_stopped_is_found_by_exploration() {
    race::find(|| replied_to_while_it_is_stopped(revive_what_is_shown_interrupted));
}

// Anything at once.

/// A reply, a stop, a suspend and an interrupt reach one run together, and the engine quits.
#[test]
fn whatever_reaches_a_run_at_once_the_engine_can_quit() {
    race::explore(|| async {
        let rig = Rig::new(1);
        let id = rig.launch(ASK);
        rig.launch("work");
        let first = rig.reply(&id, HANG);
        let second = rig.reply(&id, "go on");
        let [a, b, c] = [id.clone(), id.clone(), id.clone()];
        let suspend = rig.beside(|runner| async move { runner.suspend(&a).await });
        let interrupt = rig.beside(|runner| async move { runner.interrupt(&b).await });
        let third = rig.beside(|runner| async move {
            race::pause().await;
            runner.reply(&c, HANG).await
        });
        // Each may be refused, by the state it finds; none may hang.
        for call in [first, second, suspend, interrupt, third] {
            let _ = call.await.expect("a call");
        }
        one_child_at_a_time(&id);
        rig.quit(1).await;
    });
}

// Two launches from one budget.

/// Two `subagent` calls of one response each take 600 of the 1,000 tokens the parent has left: one of them is refused.
async fn two_launches(launch: fn(&Arc<Runner>, LaunchRequest) -> Result<RunId>) {
    let rig = Rig::new(2);
    let calls = [(); 2].map(|()| {
        let req = LaunchRequest {
            budget: Some(tokens(600)),
            ..rig.req(HANG)
        };
        rig.beside(|runner| async move { launch(&runner, req) })
    });
    let mut launched = 0;
    for call in calls {
        launched += usize::from(call.await.expect("a call").is_ok());
    }
    assert_eq!(launched, 1, "the parent's rest was given away twice");
    rig.quit(2).await;
}

/// What a parent with 1,000 tokens for its runs has left.
fn rest_of(runner: &Arc<Runner>) -> Remaining {
    let registry = Arc::clone(&runner.registry);
    Arc::new(move || tokens(1_000_u64.saturating_sub(total(&registry, charge).tokens)))
}

#[test]
fn two_launches_at_once_do_not_share_one_rest() {
    race::explore(|| two_launches(|runner, req| launch_allocated(runner, Some(&rest_of(runner)), req)));
}

/// The rest read, and the launch after it, with nothing held.
#[test]
#[should_panic(expected = "the parent's rest was given away twice")]
fn a_rest_read_before_the_launch_is_found_by_exploration() {
    race::find(|| {
        two_launches(|runner, req| {
            let allocation = allocation_of(Some(&rest_of(runner)), req.budget).map_err(Error::Budget)?;
            runner.launch_with(req, allocation)
        })
    });
}
