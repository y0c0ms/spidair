//! The `queue:` lines of `spidair.log`: the timeline a report about a lost or late message is read from.
#![expect(clippy::expect_used, reason = "tests fail on misuse")]

use std::cell::RefCell;

use serde_json::json;
use spidair_agent::recovered_result;
use spidair_types::{ToolOutput, UserMessage, set_log_hook};

use crate::common::{Mock, Reply, agent, call, calls, text};

thread_local! {
    /// The `queue:` lines of the test on this thread: a test and the tasks of its runtime share one thread.
    static LINES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// The `queue:` lines of a run on `replies`, with what `meanwhile` queues once the run is active.
async fn lines_of(replies: Vec<Reply>, meanwhile: impl FnOnce(&spidair_agent::Agent)) -> Vec<String> {
    // The first call of the process sets the hook; it is the same for every test.
    set_log_hook(|line| {
        if line.starts_with("queue:") {
            LINES.with_borrow_mut(|lines| lines.push(line.to_owned()));
        }
    });
    LINES.take();
    let mock = Mock::new(replies);
    let agent = agent(&mock);
    agent.start(UserMessage::new("go"));
    meanwhile(&agent);
    tokio::time::timeout(std::time::Duration::from_secs(10), agent.wait_idle())
        .await
        .expect("the run ends");
    assert_eq!(mock.count(), 2, "what was queued, or the tool result, had its answer");
    LINES.take()
}

#[tokio::test]
async fn a_steer_that_the_end_of_a_run_delivers_is_logged_when_it_comes_and_when_it_goes() {
    let lines = lines_of(vec![text("answer"), text("second")], |agent| {
        agent.steer(UserMessage::new("late"));
    });
    assert_eq!(
        lines.await,
        [
            "queue: steer queued (steering 1, follow-up 0)",
            "queue: steer delivered at run end (steering 0, follow-up 0)",
        ]
    );
}

#[tokio::test]
async fn a_steer_that_joins_after_a_tool_call_is_logged_as_taken_there() {
    let replies = vec![calls(vec![call("c1", "echo", json!({}))]), text("second")];
    let lines = lines_of(replies, |agent| agent.steer(UserMessage::new("also this")));
    assert_eq!(
        lines.await,
        [
            "queue: steer queued (steering 1, follow-up 0)",
            "queue: 1 steer(s) taken at a tool boundary",
        ]
    );
}

/// A line of a steer nobody sent would send the reader of the log after a message that never was.
#[tokio::test]
async fn a_run_without_a_queued_message_logs_no_delivery() {
    let tool_turn = vec![calls(vec![call("c1", "echo", json!({}))]), text("done")];
    assert_eq!(lines_of(tool_turn, |_| {}).await, [""; 0], "a tool call");
    let job_result = lines_of(vec![text("answer"), text("second")], |agent| {
        agent.deliver(recovered_result("run-old", "subagent", &ToolOutput::text("the report")));
    });
    assert_eq!(job_result.await, [""; 0], "a job's result at the end of the run");
}
