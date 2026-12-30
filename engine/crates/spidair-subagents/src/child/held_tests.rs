//! The reader of a child that ended its reply while its job runs: what a steer, an interrupt and its output do then.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::tests::reader;
use super::*;

fn drain(rx: &mut mpsc::UnboundedReceiver<ChildEvent>) -> Vec<ChildEvent> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

/// A reader held for `job-1`, with the lines it writes to the child.
fn held() -> (
    Reader,
    mpsc::UnboundedReceiver<ChildEvent>,
    mpsc::UnboundedSender<String>,
    mpsc::UnboundedReceiver<String>,
) {
    let (mut reader, mut events) = reader();
    let (commands, lines) = mpsc::unbounded_channel();
    reader.replies = commands.downgrade();
    reader.handle(&json!({"type": "job_started", "jobId": "job-1"}));
    let reply =
        json!({"role": "assistant", "content": [{"type": "text", "text": "I will report"}], "stopReason": "stop"});
    reader.handle(&json!({"type": "agent_end", "messages": [reply]}));
    reader.handle(&json!({"type": "agent_settled", "aborted": false}));
    drain(&mut events);
    (reader, events, commands, lines)
}

fn waits(reader: &Reader) -> bool {
    lock(&reader.turn).held.is_some()
}

/// What [`Child::abort`] notes before the reader hears of it.
fn asked_to_interrupt(reader: &Reader) {
    lock(&reader.turn).interrupt = Interrupt::Asked;
}

/// The types of the lines written to the child since the last look.
fn sent(lines: &mut mpsc::UnboundedReceiver<String>) -> Vec<Value> {
    let lines = std::iter::from_fn(|| lines.try_recv().ok());
    lines
        .map(|line| serde_json::from_str::<Value>(&line).expect("json")["type"].clone())
        .collect()
}

fn run_of(reader: &mut Reader, text: &str, aborted: bool) {
    let stop = if aborted { "aborted" } else { "stop" };
    let reply = json!({"role": "assistant", "content": [{"type": "text", "text": text}], "stopReason": stop});
    reader.handle(&json!({"type": "agent_end", "messages": [reply]}));
    reader.handle(&json!({"type": "agent_settled", "aborted": aborted}));
}

fn ends(events: &mut mpsc::UnboundedReceiver<ChildEvent>) -> Vec<String> {
    let ends = drain(events).into_iter().filter_map(|event| match event {
        ChildEvent::Idle { text, .. } => Some(text),
        _ => None,
    });
    ends.collect()
}

/// An abort leaves the child's jobs running, and the result of one starts a run in the idle child. It was taken for the
/// child's work: the run that was interrupted ended `done`, after it had gone on spending and writing.
#[tokio::test]
async fn a_run_a_child_starts_by_itself_after_an_interrupt_is_aborted_and_ends_nothing() {
    let (mut reader, mut events) = reader();
    let (commands, mut lines) = mpsc::unbounded_channel();
    reader.replies = commands.downgrade();
    reader.handle(&json!({"type": "job_started", "jobId": "job-1"}));
    asked_to_interrupt(&reader);
    run_of(&mut reader, "cut", true);
    assert_eq!(ends(&mut events), ["cut"]);
    for _ in 0..2 {
        reader.handle(&json!({"type": "job_finished", "jobId": "job-1"}));
        reader.handle(&json!({"type": "agent_start"}));
        assert_eq!(sent(&mut lines), ["abort"]);
        run_of(&mut reader, "worked on", false);
        assert_eq!(ends(&mut events), Vec::<String>::new());
    }
    // A reply: what the child does now is its work again.
    lock(&reader.turn).interrupt = Interrupt::None;
    reader.handle(&json!({"type": "agent_start"}));
    run_of(&mut reader, "the answer", false);
    assert_eq!(sent(&mut lines), Vec::<Value>::new());
    assert_eq!(ends(&mut events), ["the answer"]);
}

/// A job that ends while the abort is on its way: its run follows the aborted one with no settle in between, and the one
/// settle that comes ends the segment.
#[tokio::test]
async fn a_run_that_follows_the_interrupted_one_at_once_is_aborted_and_ends_the_segment() {
    let (mut reader, mut events) = reader();
    let (commands, mut lines) = mpsc::unbounded_channel();
    reader.replies = commands.downgrade();
    reader.handle(&json!({"type": "agent_start"}));
    assert_eq!(sent(&mut lines), Vec::<Value>::new());
    asked_to_interrupt(&reader);
    reader.handle(&json!({"type": "agent_start"}));
    assert_eq!(sent(&mut lines), ["abort"]);
    run_of(&mut reader, "cut", true);
    assert_eq!(ends(&mut events), ["cut"]);
}

/// The steer of a held child is on its way when the interrupt comes: the last reply does not answer it, the run the
/// steer starts is aborted and ends the segment.
#[tokio::test]
async fn an_interrupt_behind_a_steer_aborts_the_run_the_steer_starts() {
    let (mut reader, mut events, _commands, mut lines) = held();
    lock(&reader.turn).steers = 1;
    asked_to_interrupt(&reader);
    reader.interrupted();
    assert_eq!(ends(&mut events), Vec::<String>::new());
    assert_eq!(sent(&mut lines), ["abort"]);
    reader.handle(&json!({"type": "agent_start"}));
    assert!(!waits(&reader));
    run_of(&mut reader, "cut", true);
    assert_eq!(ends(&mut events), ["cut"]);
}

/// The answer to the steer of a held child, with an interrupt before it (`early`) or after it.
fn interrupt_around(
    reader: &mut Reader,
    events: &mut mpsc::UnboundedReceiver<ChildEvent>,
    response: &Value,
    early: bool,
) {
    if early {
        asked_to_interrupt(reader);
        reader.handle(response);
        return;
    }
    reader.handle(response);
    assert_eq!(ends(events), Vec::<String>::new());
    assert!(waits(reader));
    reader.interrupted();
}

/// A steer that starts no run (refused, or handled at once) leaves the wait, and an interrupt ends it as before.
#[tokio::test]
async fn a_steer_that_starts_no_run_leaves_the_wait_to_an_interrupt() {
    let refused = json!({"type": "response", "command": "prompt", "id": STEER_ID, "success": false, "error": "no"});
    let handled = json!({"type": "response", "command": "prompt", "id": STEER_ID, "success": true,
                         "data": {"disposition": "handled"}});
    for response in [refused, handled] {
        // The interrupt comes before the answer to the steer, and after it.
        for early in [true, false] {
            let (mut reader, mut events, _commands, _lines) = held();
            lock(&reader.turn).steers = 1;
            interrupt_around(&mut reader, &mut events, &response, early);
            assert_eq!(ends(&mut events), ["I will report"], "interrupt first: {early}");
            assert!(!waits(&reader));
        }
    }
}

/// A run started in the background is in no result of the `subagent` tool but its job's: the lead's parent never heard of
/// it, nor of what it spent.
#[tokio::test]
async fn a_finished_job_reports_its_runs_as_the_subtree() {
    let runs = json!([{"id": "run-1", "agent": "a", "task": "t", "status": "done", "depth": 2, "cwd": "/",
                       "output": "/o", "startedMs": 1, "turns": 1, "toolCalls": 0, "tokens": 3015, "activity": ""}]);
    let (mut reader, mut events) = reader();
    reader.handle(&json!({"type": "job_finished", "jobId": "job-1", "result": {"details": {"runs": runs}}}));
    reader.handle(&json!({"type": "job_finished", "jobId": "job-2", "result": {"content": []}}));
    let got = drain(&mut events);
    assert!(
        matches!(&got[..], [ChildEvent::Subtree(nodes)] if nodes[0].tokens == 3015),
        "{got:?}"
    );
}

#[tokio::test]
async fn an_interrupt_ends_the_wait_and_aborts_a_run_that_has_started_meanwhile() {
    let (mut reader, mut events, _commands, mut lines) = held();
    assert!(waits(&reader));
    reader.interrupted();
    assert_eq!(
        drain(&mut events),
        [ChildEvent::Idle {
            text: "I will report".into(),
            is_error: false
        }]
    );
    assert!(!waits(&reader));
    assert!(lines.try_recv().is_err(), "nothing runs that an abort would end");
    // The interrupt came as the child started on the job's result: there is no wait to end, the run is aborted.
    reader.interrupted();
    assert_eq!(drain(&mut events), []);
    let sent: Value = serde_json::from_str(&lines.try_recv().expect("a line")).expect("json");
    assert_eq!(sent, json!({"type": "abort"}));
}

#[tokio::test]
async fn a_new_run_of_the_child_ends_the_wait() {
    let (mut reader, _events, _commands, _lines) = held();
    reader.handle(&json!({"type": "agent_start"}));
    assert!(!waits(&reader));
}

/// A steer of a held child goes as a prompt: a refusal of it, or one handled at once, does not end the run.
#[tokio::test]
async fn a_refused_steer_of_a_held_child_ends_no_run() {
    let (mut reader, mut events, _commands, _lines) = held();
    reader.handle(&json!({"type": "response", "command": "prompt", "id": STEER_ID, "success": false, "error": "no"}));
    reader.handle(
        &json!({"type": "response", "command": "prompt", "id": STEER_ID, "success": true,
                          "data": {"disposition": "handled"}}),
    );
    assert_eq!(drain(&mut events), [ChildEvent::Activity("steer rejected: no".into())]);
    assert!(waits(&reader), "still waiting for the job");
}

/// A child that prints is heard from at most once a minute, whatever it prints.
#[tokio::test(start_paused = true)]
async fn a_child_that_prints_is_heard_once_a_minute() {
    let (mut reader, mut events) = reader();
    let print = |reader: &mut Reader| reader.line(b"{\"type\":\"job_progress\"}\n");
    print(&mut reader);
    assert_eq!(drain(&mut events), [], "it has just started");
    tokio::time::advance(HEARD_EVERY).await;
    print(&mut reader);
    print(&mut reader);
    assert_eq!(drain(&mut events), [ChildEvent::Heard]);
    tokio::time::advance(Duration::from_mins(10)).await;
    print(&mut reader);
    assert_eq!(drain(&mut events), [ChildEvent::Heard]);
}

fn steer_is_read(reader: &mut Reader) {
    reader.handle(&json!({"type": "message_end", "message": {"role": "user", "content": "the answer"}}));
}

fn silence_of(reader: &Reader) -> Duration {
    let turn = lock(&reader.turn);
    turn.held.as_ref().expect("held").until - Instant::now()
}

/// The child ended its reply as the steer was written to it. That end went for the end of the run, and the child was stopped
/// with the operator's answer unread.
#[tokio::test(start_paused = true)]
async fn the_end_of_a_reply_waits_for_a_steer_the_child_has_not_read() {
    let question = json!({"type": "tool_execution_start", "toolName": "contact_supervisor",
                          "args": {"reason": "need_decision", "message": "which one?"}});
    for (asks, stop) in [(false, "stop"), (true, "stop"), (false, "error")] {
        let (mut reader, mut events) = reader();
        if asks {
            reader.handle(&question);
        }
        lock(&reader.turn).steers = 1;
        let reply =
            json!({"role": "assistant", "content": [{"type": "text", "text": "before it"}], "stopReason": stop});
        reader.handle(&json!({"type": "agent_end", "messages": [reply]}));
        reader.handle(&json!({"type": "agent_settled", "aborted": false}));
        assert_eq!(ends(&mut events), Vec::<String>::new(), "asks: {asks}, {stop}");
        assert_eq!(silence_of(&reader), STEER_UNREAD);
        reader.handle(&json!({"type": "agent_start"}));
        steer_is_read(&mut reader);
        run_of(&mut reader, "with it", false);
        assert_eq!(ends(&mut events), ["with it"]);
        assert!(lock(&reader.turn).ended);
    }
}

#[tokio::test(start_paused = true)]
async fn a_steer_read_during_the_reply_holds_nothing_back() {
    let (mut reader, mut events) = reader();
    lock(&reader.turn).steers = 2;
    steer_is_read(&mut reader);
    run_of(&mut reader, "with the first", false);
    assert_eq!(ends(&mut events), Vec::<String>::new());
    reader.handle(&json!({"type": "agent_start"}));
    steer_is_read(&mut reader);
    run_of(&mut reader, "with both", false);
    assert_eq!(ends(&mut events), ["with both"]);
    // With a job of its own the child is waited for as long as before.
    reader.handle(&json!({"type": "job_started", "jobId": "job-1"}));
    run_of(&mut reader, "and a job", false);
    assert_eq!(silence_of(&reader), JOBS_SILENT);
}

/// What was waited for does not come: the reply before it is the report, without a word about jobs.
#[tokio::test]
async fn a_steer_that_starts_nothing_leaves_the_reply_before_it() {
    let refused = json!({"type": "response", "command": "prompt", "id": STEER_ID, "success": false, "error": "no"});
    for give_up in [false, true] {
        let (mut reader, mut events) = reader();
        lock(&reader.turn).steers = 1;
        run_of(&mut reader, "before it", false);
        assert!(waits(&reader));
        if give_up {
            reader.release_held();
        } else {
            reader.handle(&refused);
        }
        let ended = ends(&mut events);
        let unread = if give_up {
            "\n\n[A message sent to this run was never read"
        } else {
            ""
        };
        assert_eq!(ended.len(), 1);
        assert!(ended[0].starts_with(&format!("before it{unread}")), "{ended:?}");
        assert_eq!(ended[0] == "before it", !give_up);
        let turn = lock(&reader.turn);
        assert!(turn.held.is_none() && turn.ended && turn.steers == 0);
    }
    // One of two is refused: the other one is still on its way.
    let (mut reader, mut events) = reader();
    lock(&reader.turn).steers = 2;
    run_of(&mut reader, "before it", false);
    reader.handle(&refused);
    assert_eq!(ends(&mut events), Vec::<String>::new());
    assert!(waits(&reader));
}

/// An abort ends the turn at once, whatever is on its way.
#[tokio::test]
async fn an_abort_waits_for_no_steer() {
    let (mut reader, mut events) = reader();
    lock(&reader.turn).steers = 1;
    run_of(&mut reader, "cut", true);
    assert_eq!(ends(&mut events), ["cut"]);
    assert!(lock(&reader.turn).ended);
}

/// A loaded machine takes longer than a moment to read a prompt. The run's end stops the child, so a steer that is
/// still unread is waited for: the operator's answer would be lost with it.
#[tokio::test(start_paused = true)]
async fn a_steer_that_is_unread_is_waited_for_longer_than_the_next_run() {
    let (mut reader, _events) = reader();
    lock(&reader.turn).steers = 1;
    run_of(&mut reader, "before it", false);
    tokio::time::advance(NEXT_RUN * 2).await;
    assert!(!reader.overdue(), "still waiting");
    tokio::time::advance(STEER_UNREAD).await;
    assert!(reader.overdue());
    // Nothing on its way: the next run has its short time.
    let (mut other, _events) = self::reader();
    lock(&other.turn).steers = 0;
    other.handle(&json!({"type": "job_started", "jobId": "job-9"}));
    run_of(&mut other, "x", false);
    other.handle(&json!({"type": "job_finished", "jobId": "job-9"}));
    tokio::time::advance(NEXT_RUN).await;
    assert!(other.overdue());
}

/// A steer to a child that already waits moves the end of the wait, else the timer set before it fires as it stood.
/// And a run that ends with nothing unread says nothing about a message.
#[tokio::test(start_paused = true)]
async fn a_steer_to_a_waiting_child_moves_the_end_of_the_wait() {
    let (mut reader, mut events) = reader();
    lock(&reader.turn).steers = 1;
    run_of(&mut reader, "before it", false);
    tokio::time::advance(STEER_UNREAD.checked_sub(NEXT_RUN).expect("longer")).await;
    lock(&reader.turn).steered(Instant::now());
    assert_eq!(silence_of(&reader), STEER_UNREAD);
    assert_eq!(lock(&reader.turn).steers, 2);
    let (mut job, mut job_events, _commands, _lines) = held();
    job.release_held();
    let ended = ends(&mut job_events);
    assert!(!ended[0].contains("never read"), "{ended:?}");
    drain(&mut events);
}

/// An abort that reaches an idle child has nothing to end. Noted anyway, it aborted the run that a job of the child
/// started later, as one nobody had asked for.
#[tokio::test]
async fn an_abort_of_an_idle_child_does_not_abort_its_next_run() {
    let (mut reader, mut events) = reader();
    let (commands, mut lines) = mpsc::unbounded_channel();
    reader.replies = commands.downgrade();
    run_of(&mut reader, "done", false);
    assert!(!lock(&reader.turn).ask_to_end());
    reader.handle(&json!({"type": "job_started", "jobId": "job-1"}));
    reader.handle(&json!({"type": "job_finished", "jobId": "job-1"}));
    reader.handle(&json!({"type": "agent_start"}));
    assert_eq!(sent(&mut lines), Vec::<Value>::new());
    drain(&mut events);
}

/// A forgotten job that prints progress every so often does not keep its report for ever: only a change of the jobs (or
/// a new run) moves the 30-minute wait.
#[tokio::test(start_paused = true)]
async fn job_progress_lines_do_not_extend_the_wait() {
    let (mut reader, _events, _commands, _lines) = held();
    let until = lock(&reader.turn).held.as_ref().unwrap().until;
    tokio::time::advance(Duration::from_mins(20)).await;
    reader.handle(&json!({"type": "job_progress", "jobId": "job-1", "output": "GET /health 2"}));
    let after = lock(&reader.turn).held.as_ref().unwrap().until;
    assert_eq!(after, until, "a progress line does not move the wait");
}

/// One subtree node that does not read costs that node only: the others still update the tree.
#[test]
fn a_bad_subtree_node_does_not_drop_the_others() {
    let (r, mut rx) = reader();
    let good = json!({
        "id": "run-1", "agent": "worker", "task": "t", "status": "running", "depth": 1,
        "cwd": "/w", "output": "/o", "startedMs": 0, "turns": 0, "toolCalls": 0, "tokens": 0,
        "activity": ""
    });
    r.subtree(&json!({"details": {"runs": [good, {"id": "run-2"}]}}));
    let ChildEvent::Subtree(nodes) = rx.try_recv().unwrap() else {
        panic!("expected a subtree");
    };
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].id, "run-1");
}
