//! Shows agent events: streamed text on stdout, one short line per tool call on stderr, or (json mode) one
//! event per line on stdout.

use std::io::Write;

use serde_json::Value;
use spidair_types::{
    AgentEvent, AssistantEvent, Message, REFUSED_PROMPT_KEY, RequestWait, StopReason, blocks_text, ids,
};

/// Longest tool line on stderr, in characters.
const TOOL_LINE: usize = 120;

/// Writes events to `out` (answers) and `err` (tool lines, errors).
pub(crate) struct Renderer<O, E> {
    json: bool,
    out: O,
    err: E,
    /// Whether the last thing written to `out` ended a line.
    at_line_start: bool,
    /// Why the last assistant message failed, if it did.
    failure: Option<String>,
    /// The wait of the request that was last told of, while it goes on.
    waiting: Option<RequestWait>,
    /// The first write to `out` that failed (a full disk, a closed pipe): the answer is incomplete, so the run fails.
    write_error: Option<String>,
}

/// The argument most worth showing for a tool call: a path, a command or a pattern; else the whole object.
fn tool_summary(name: &str, args: &Value) -> String {
    let key = ["command", "path", "pattern", "id"]
        .into_iter()
        .find_map(|k| args.get(k).and_then(Value::as_str));
    let text = key.map_or_else(|| args.to_string(), str::to_owned);
    let line = format!("[{name}] {}", text.replace('\n', " "));
    match line.char_indices().nth(TOOL_LINE) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line,
    }
}

impl<O: Write, E: Write> Renderer<O, E> {
    pub(crate) fn new(json: bool, out: O, err: E) -> Self {
        Self {
            json,
            out,
            err,
            at_line_start: true,
            failure: None,
            waiting: None,
            write_error: None,
        }
    }

    /// Why the last run failed (error or abort), or why its answer could not be written, if it did.
    pub(crate) fn failure(&self) -> Option<&str> {
        self.failure.as_deref().or(self.write_error.as_deref())
    }

    /// Keeps the first failed write to `out`.
    fn kept(&mut self, written: std::io::Result<()>) {
        if let Err(e) = written
            && self.write_error.is_none()
        {
            self.write_error = Some(format!("The answer could not be written: {e}"));
        }
    }

    /// Ends the current output line, if one is open.
    pub(crate) fn end_line(&mut self) {
        if !self.at_line_start {
            let written = writeln!(self.out);
            self.kept(written);
            self.at_line_start = true;
        }
        let written = self.out.flush();
        self.kept(written);
    }

    /// Shows the line mode's input prompt `> ` (the user's Enter ends the line).
    pub(crate) fn prompt(&mut self) {
        self.end_line();
        let written = write!(self.out, "> ");
        self.kept(written);
        let written = self.out.flush();
        self.kept(written);
    }

    /// Writes a JSON value as one line (json mode only).
    pub(crate) fn json_line(&mut self, value: &impl serde::Serialize) {
        if let Ok(line) = serde_json::to_string(value) {
            let written = writeln!(self.out, "{line}");
            self.kept(written);
            let written = self.out.flush();
            self.kept(written);
        }
    }

    /// Shows a plan that no approver answered: as text on stdout, or as a JSON line in json mode.
    pub(crate) fn plan(&mut self, plan: &str) {
        if self.json {
            self.json_line(&serde_json::json!({"type": "plan", "plan": plan}));
            return;
        }
        self.end_line();
        let written = writeln!(self.out, "{plan}");
        self.kept(written);
        let written = self.out.flush();
        self.kept(written);
    }

    /// Writes a line to stderr.
    pub(crate) fn note(&mut self, line: &str) {
        self.end_line();
        let _ = writeln!(self.err, "{line}");
    }

    /// The request waits: a line on stderr says why and until when. A check that is refused again adds none.
    fn wait_started(&mut self, wait: &RequestWait) {
        if !self.waiting.as_ref().is_some_and(|shown| shown.is_same_wait(wait)) {
            for line in wait.notice(ids::now_ms(), "Ctrl+C") {
                self.note(&line);
            }
        }
        self.waiting = Some(wait.clone());
    }

    /// Shows one event.
    pub(crate) fn event(&mut self, event: &AgentEvent) {
        if let AgentEvent::AgentStart = event {
            self.failure = None;
        }
        // A response that ends the run cleanly after an error (an overflow compacted and retried) clears the failure.
        if let AgentEvent::MessageEnd { message } = event
            && let Message::Assistant(m) = message.as_ref()
        {
            self.failure = match m.stop_reason {
                StopReason::Error | StopReason::Aborted => Some(
                    m.error_message
                        .clone()
                        .unwrap_or_else(|| format!("Request {}", m.stop_reason.as_str())),
                ),
                _ => None,
            };
        }
        // A refused new prompt: its turn ends with the refusal, which replaces the provider's message the failure showed.
        if let AgentEvent::TurnEnd { message, .. } = event
            && let Message::Assistant(m) = message.as_ref()
            && m.extra.contains_key(REFUSED_PROMPT_KEY)
        {
            self.failure.clone_from(&m.error_message);
        }
        if self.json {
            // `agent_settled` is an rpc line: print mode's stream ends at `agent_end`, as it always did.
            if !matches!(event, AgentEvent::AgentSettled { .. }) {
                self.json_line(event);
            }
            // The stream itself cannot say that it was cut.
            if let (AgentEvent::AgentEnd { .. }, Some(why)) = (event, &self.write_error) {
                let _ = writeln!(self.err, "{why}");
            }
            return;
        }
        match event {
            AgentEvent::MessageUpdate {
                assistant_message_event: AssistantEvent::TextDelta { delta, .. },
            } => {
                let written = write!(self.out, "{delta}");
                self.kept(written);
                let written = self.out.flush();
                self.kept(written);
                self.at_line_start = delta.ends_with('\n');
            }
            AgentEvent::RequestWait { wait } => self.wait_started(wait),
            AgentEvent::RequestWaitEnd { resumed, waited_ms } => {
                if let Some(wait) = self.waiting.take() {
                    self.note(&wait.outcome(*resumed, *waited_ms));
                }
            }
            AgentEvent::ToolExecutionStart { tool_name, args, .. } => self.note(&tool_summary(tool_name, args)),
            AgentEvent::JobStarted { job_id, summary, .. } => self.note(&format!("[job {job_id}] started: {summary}")),
            AgentEvent::JobFinished {
                job_id,
                result,
                cancelled,
                ..
            } => {
                let state = match (*cancelled, result.is_error) {
                    (true, _) => "cancelled",
                    (false, true) => "failed",
                    (false, false) => "done",
                };
                let text = blocks_text(&result.content);
                let first = text.lines().next().unwrap_or("");
                self.note(&format!("[job {job_id}] {state}: {first}"));
            }
            AgentEvent::AgentEnd { .. } => {
                self.end_line();
                if let Some(why) = self.failure().map(str::to_owned) {
                    let _ = writeln!(self.err, "{why}");
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use spidair_types::{AssistantMessage, ToolOutput};

    /// An output that takes nothing: a full disk or a closed pipe. Each error is numbered, to see which one is kept.
    struct Full(usize);

    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            self.0 += 1;
            Err(std::io::Error::other(format!("no space left on device ({})", self.0)))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn an_answer_that_could_not_be_written_fails_the_run_and_says_so() {
        for json in [false, true] {
            let mut r = Renderer::new(json, Full(0), Vec::new());
            r.event(&AgentEvent::AgentStart);
            r.event(&delta("the answer"));
            r.event(&AgentEvent::AgentEnd { messages: Vec::new() });
            assert_eq!(
                r.failure(),
                Some("The answer could not be written: no space left on device (1)"),
                "json {json}"
            );
            let err = String::from_utf8(r.err.clone()).unwrap_or_default();
            assert!(err.contains("could not be written"), "json {json}: {err}");
        }
    }

    #[test]
    fn the_line_prompt_is_written_and_a_failed_write_of_it_is_kept() {
        let mut r = Renderer::new(false, Vec::new(), Vec::new());
        r.prompt();
        assert_eq!(r.out, b"> ");
        assert_eq!(r.failure(), None);
        let mut full = Renderer::new(false, Full(0), Vec::new());
        full.prompt();
        assert!(full.failure().is_some_and(|why| why.contains("could not be written")));
    }

    fn delta(text: &str) -> AgentEvent {
        AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::TextDelta {
                content_index: 0,
                delta: text.into(),
            },
        }
    }

    fn end(reason: StopReason, error: Option<&str>) -> AgentEvent {
        AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(AssistantMessage {
                stop_reason: reason,
                error_message: error.map(str::to_owned),
                ..AssistantMessage::default()
            })),
        }
    }

    fn run(json: bool, events: &[AgentEvent]) -> (String, String, Option<String>) {
        let mut r = Renderer::new(json, Vec::new(), Vec::new());
        for e in events {
            r.event(e);
        }
        let failure = r.failure().map(str::to_owned);
        let out = String::from_utf8(r.out).unwrap();
        (out, String::from_utf8(r.err).unwrap(), failure)
    }

    #[test]
    fn text_mode_streams_answers_and_tool_lines() {
        let events = [
            AgentEvent::AgentStart,
            delta("Look"),
            AgentEvent::ToolExecutionStart {
                tool_call_id: "c".into(),
                tool_name: "read".into(),
                args: json!({"path": "a.txt"}),
            },
            delta("ing.\n"),
            AgentEvent::JobStarted {
                job_id: "job-1".into(),
                tool_call_id: "c".into(),
                summary: "sleep 9".into(),
                log: None,
            },
            AgentEvent::JobFinished {
                job_id: "job-1".into(),
                result: ToolOutput::error("exit 1\nmore"),
                exit_code: Some(1),
                cancelled: false,
            },
            delta("Done"),
            end(StopReason::Stop, None),
            AgentEvent::AgentEnd { messages: vec![] },
        ];
        let (out, err, failure) = run(false, &events);
        assert_eq!(out, "Look\ning.\nDone\n");
        assert_eq!(
            err,
            "[read] a.txt\n[job job-1] started: sleep 9\n[job job-1] failed: exit 1\n"
        );
        assert_eq!(failure, None);
    }

    #[test]
    fn a_wait_is_told_once_on_stderr_and_its_end_too() {
        let wait = |attempt| RequestWait {
            reason: spidair_types::WaitReason::UsageLimit,
            attempt,
            since: 0,
            next_try: ids::now_ms() + 900_000,
            until: Some(ids::now_ms() + 7_200_000),
            window: Some("5-hour".into()),
            status: Some(429),
            message: "429 slow down".into(),
        };
        let (out, err, _) = run(
            false,
            &[
                AgentEvent::RequestWait { wait: wait(1) },
                AgentEvent::RequestWait { wait: wait(2) },
                AgentEvent::RequestWaitEnd {
                    resumed: true,
                    waited_ms: 7_200_000,
                },
            ],
        );
        assert_eq!(out, "", "the answer's stream stays clean");
        let lines: Vec<&str> = err.lines().collect();
        assert_eq!(lines.len(), 3, "{err}");
        assert!(
            lines[0].starts_with("5-hour usage limit reached. Waiting until "),
            "{err}"
        );
        assert_eq!(
            lines[1],
            "Ctrl+C stops waiting; a new model is used only after that. The provider said: 429 slow down"
        );
        assert_eq!(lines[2], "Waited 2h 0m for the 5-hour usage limit. The turn continued.");
    }

    #[test]
    fn failures_are_reported() {
        let (_, err, failure) = run(
            false,
            &[
                end(StopReason::Error, Some("boom")),
                AgentEvent::AgentEnd { messages: vec![] },
            ],
        );
        assert_eq!((err.as_str(), failure.as_deref()), ("boom\n", Some("boom")));
        let (_, _, failure) = run(false, &[end(StopReason::Aborted, None)]);
        assert_eq!(failure.as_deref(), Some("Request aborted"));
        let (_, _, failure) = run(false, &[end(StopReason::Error, None), AgentEvent::AgentStart]);
        assert_eq!(failure, None);
    }

    #[test]
    fn json_mode_writes_one_event_per_line() {
        let (out, err, _) = run(true, &[AgentEvent::AgentStart, delta("x")]);
        let lines: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines[0], json!({"type": "agent_start"}));
        assert_eq!(lines[1]["assistantMessageEvent"]["delta"], "x");
        assert_eq!(err, "");
    }

    #[test]
    fn tool_lines_are_short() {
        assert_eq!(tool_summary("bash", &json!({"command": "ls\n-l"})), "[bash] ls -l");
        assert_eq!(tool_summary("x", &json!({"a": 1})), "[x] {\"a\":1}");
        let long = tool_summary("bash", &json!({"command": "é".repeat(300)}));
        assert_eq!(long.chars().count(), TOOL_LINE + 1);
        assert!(long.ends_with('…'));
    }
}
