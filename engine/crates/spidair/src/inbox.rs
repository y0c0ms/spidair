//! The inbox tools of the agent: `answer`, `ask` and `progress`. A tool checks its arguments and says what it did; the
//! session records the call when its result is saved (see `spidair_session::save_event`), so a tool needs no session
//! handle and works in every mode that saves its session.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use spidair_compact::ASK_RECEIPT;
use spidair_session::{ANSWER_TOOL, ASK_HANDLE_DETAIL, ASK_TOOL, PROGRESS_TOOL};
use spidair_types::{BoxFuture, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

use crate::compact_host::{SharedSession, lock};

/// The most options an `ask` question offers.
const MAX_OPTIONS: usize = 8;

/// The inbox tools, in the order the prompt lists them. None without a session (`session` is `None`): nothing would be
/// recorded, so the tools are not offered. The `answer` tool reads the session to tell whether a thread is open, `ask` to
/// number its question. `replies_to_runs`: this host sends a subagent run the chat answer to its question (the terminal
/// screen does), which the `answer` result then says.
pub fn tools(session: Option<&SharedSession>, replies_to_runs: bool) -> Vec<Arc<dyn Tool>> {
    let Some(session) = session else {
        return Vec::new();
    };
    vec![
        Arc::new(AnswerTool {
            session: Arc::clone(session),
            replies_to_runs,
        }),
        Arc::new(AskTool {
            session: Arc::clone(session),
            issued: AtomicU64::new(0),
        }),
        Arc::new(ProgressTool),
    ]
}

/// Runs a tool that has no await point: the outcome is ready at once.
fn done(output: ToolOutput) -> BoxFuture<'static, Result<ToolOutcome>> {
    Box::pin(std::future::ready(Ok(ToolOutcome::Done(output))))
}

/// The `answer` tool: it needs a thread that is open, else it says so and records nothing.
struct AnswerTool {
    session: SharedSession,
    replies_to_runs: bool,
}

impl Tool for AnswerTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: ANSWER_TOOL.into(),
            description: "Send your answer to the operator's open question in their inbox thread. Use it for a late \
                          or combined answer. Without thread_or_message_id it goes to the latest open thread."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["text"],
                "properties": {
                    "thread_or_message_id": {"type": "string", "description": "Thread id, or id of a message in it."},
                    "text": {"type": "string", "description": "The answer."},
                },
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let text = args
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if text.is_empty() {
            return done(ToolOutput::error("answer needs a non-empty text"));
        }
        let target = args
            .get("thread_or_message_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let question = lock(&self.session).chat_question(target).ok().flatten();
        if let Some(question) = question {
            let said = match question.run {
                None => "Recorded: the question is closed with the operator's answer.".to_owned(),
                Some(run) if self.replies_to_runs => format!(
                    "Recorded: {} run {} asked this too and is sent the answer now, so do not send it yourself. The \
                     question closes once the run has it.",
                    run.agent, run.id
                ),
                Some(run) => format!(
                    "Recorded, but {} run {} asked this too and has not got the answer: send it to the run. The \
                     question stays open.",
                    run.agent, run.id
                ),
            };
            return done(ToolOutput::text(said));
        }
        match lock(&self.session).has_thread_for_answer(target) {
            Ok(true) => done(ToolOutput::text("Answer sent to the operator's inbox.")),
            Ok(false) => done(ToolOutput::error(
                "no open thread: nothing is waiting for an answer, so nothing was sent",
            )),
            Err(e) => done(ToolOutput::error(format!("answer not sent: {e}"))),
        }
    }
}

/// The `ask` tool.
struct AskTool {
    session: SharedSession,
    /// The last number given to a question: two asks of one response are both given one before either is recorded.
    issued: AtomicU64,
}

impl AskTool {
    /// The number of a new question (see [`spidair_session::ask_handle`]).
    fn next_number(&self) -> u64 {
        // A session that cannot be read records nothing, so the number names nothing.
        let recorded = lock(&self.session).last_ask_number().unwrap_or(0);
        self.issued.fetch_max(recorded, Ordering::Relaxed);
        self.issued.fetch_add(1, Ordering::Relaxed) + 1
    }
}

impl Tool for AskTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: ASK_TOOL.into(),
            description: "Ask the operator about something that does not block your next step; the run keeps going. \
                          default (one of options) is taken if they do not answer by the end of the run. If you need \
                          the answer to continue, use ask_user_question."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["question"],
                "properties": {
                    "question": {"type": "string"},
                    "options": {"type": "array", "items": {"type": "string"}, "maxItems": MAX_OPTIONS},
                    "default": {"type": "string", "description": "One of options."},
                    "recommended": {"type": "string", "description": "One of options."},
                },
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        done(ask_output(&args, self.next_number()))
    }
}

/// What the `ask` tool says back, or why the arguments are refused. The receipt names the question (see
/// [`spidair_session::ask_handle`]), so the agent can close it when the operator answers in the chat. It is said in the
/// result, not the tool's description: that text is part of the cached prompt, which must not change.
fn ask_output(args: &Value, number: u64) -> ToolOutput {
    let text = |name: &str| {
        args.get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
    };
    if text("question").is_none() {
        return ToolOutput::error("ask needs a question");
    }
    let options: Vec<&str> = args
        .get("options")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if options.len() > MAX_OPTIONS {
        return ToolOutput::error(format!("ask takes at most {MAX_OPTIONS} options"));
    }
    for name in ["default", "recommended"] {
        if args
            .get(name)
            .is_some_and(|v| !v.as_str().is_some_and(|v| options.contains(&v)))
        {
            return ToolOutput::error(format!("{name} must be one of options"));
        }
    }
    let receipt = match text("default") {
        Some(default) => {
            format!("{ASK_RECEIPT}. If the operator does not answer by the end of this run, \"{default}\" is taken.")
        }
        None => format!("{ASK_RECEIPT} without waiting for an answer."),
    };
    let handle = spidair_session::ask_handle(number);
    ToolOutput::text(format!(
        "{receipt} If they answer it in the chat instead, close it: call answer with thread_or_message_id \"{handle}\" \
         and their answer as text."
    ))
    .with_details(json!({ ASK_HANDLE_DETAIL: handle }))
}

/// The `progress` tool.
struct ProgressTool;

impl Tool for ProgressTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: PROGRESS_TOOL.into(),
            description:
                "Log a milestone the operator would want to see: a finished step or a passing check, on the path to the \
                          goal. Not for routine steps or reads."
                    .into(),
            parameters: json!({
                "type": "object",
                "required": ["text"],
                "properties": {
                    "text": {"type": "string"},
                    "track": {"type": "string", "description": "Optional label of the work it belongs to."},
                },
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let text = args
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if text.is_empty() {
            return done(ToolOutput::error("progress needs a text"));
        }
        done(ToolOutput::text("Progress recorded."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn run(tool: &dyn Tool, args: Value) -> ToolOutput {
        match tool.execute("c".into(), args, ToolContext::default()).await {
            Ok(ToolOutcome::Done(out)) => out,
            other => panic!("the tool did not finish: {other:?}"),
        }
    }

    fn text_of(out: &ToolOutput) -> String {
        out.content
            .iter()
            .filter_map(|b| b.as_text().map(str::to_owned))
            .collect::<String>()
    }

    /// A session in a temporary folder, shared as the host shares it.
    fn shared_session() -> (tempfile::TempDir, SharedSession) {
        let dir = tempfile::tempdir().unwrap();
        let session = spidair_session::Session::create(dir.path(), dir.path()).unwrap();
        (dir, Arc::new(std::sync::Mutex::new(session)))
    }

    /// An `ask` call and its result, as the session saves them.
    fn asked_events(call_id: &str, question: &str, details: Option<Value>) -> [spidair_types::AgentEvent; 2] {
        use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message, ToolCall, ToolResultMessage};
        let call = ToolCall::new(call_id, ASK_TOOL, json!({ "question": question }));
        let turn = Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::ToolCall(call)],
            ..Default::default()
        });
        let result = Message::ToolResult(ToolResultMessage {
            tool_call_id: call_id.to_owned(),
            tool_name: ASK_TOOL.to_owned(),
            content: vec![ContentBlock::text("Question recorded")],
            details,
            ..Default::default()
        });
        [turn, result].map(|message| AgentEvent::MessageEnd {
            message: Box::new(message),
        })
    }

    /// Saves `events` in the session, as a run does.
    fn record(session: &SharedSession, events: &[spidair_types::AgentEvent]) {
        for event in events {
            spidair_session::save_event(&mut lock(session), event).unwrap();
        }
    }

    #[test]
    fn the_three_tools_are_named_and_described_briefly() {
        let (_dir, session) = shared_session();
        let names: Vec<String> = tools(Some(&session), true)
            .iter()
            .map(|t| t.definition().name)
            .collect();
        assert_eq!(names, ["answer", "ask", "progress"]);
        assert!(tools(None, true).is_empty(), "no session, no inbox tools");
        for tool in tools(Some(&session), true) {
            let def = tool.definition();
            assert!(def.description.len() < 260, "{} description is long", def.name);
        }
    }

    #[tokio::test]
    async fn answer_needs_text_and_an_open_thread() {
        let (_dir, session) = shared_session();
        let tool = AnswerTool {
            session,
            replies_to_runs: true,
        };
        let blank = run(&tool, json!({"text": "  "})).await;
        assert!(blank.is_error);
        assert_eq!(text_of(&blank), "answer needs a non-empty text");
        let out = run(&tool, json!({"text": "use the cache"})).await;
        assert!(out.is_error, "nothing is open, so nothing is sent");
        assert!(text_of(&out).starts_with("no open thread"), "{}", text_of(&out));
    }

    #[tokio::test]
    async fn ask_does_not_wait_and_checks_its_default() {
        let (_dir, session) = shared_session();
        let tool = AskTool {
            session,
            issued: AtomicU64::new(0),
        };
        let out = run(
            &tool,
            json!({"question": "A or B?", "options": ["A", "B"], "default": "A"}),
        )
        .await;
        assert!(!out.is_error);
        assert!(text_of(&out).contains("\"A\" is taken"), "{}", text_of(&out));
        assert!(!run(&tool, json!({"question": "Free?"})).await.is_error);
        assert!(
            run(
                &tool,
                json!({"question": "A or B?", "options": ["A", "B"], "default": "C"})
            )
            .await
            .is_error
        );
        assert!(
            run(&tool, json!({"question": "Default without options?", "default": "A"}))
                .await
                .is_error
        );
        assert!(run(&tool, json!({"question": " "})).await.is_error);
        let many: Vec<String> = (0..9).map(|i| i.to_string()).collect();
        assert!(run(&tool, json!({"question": "Many?", "options": many})).await.is_error);
    }

    /// The word in the receipt of `ask` is the word `answer` takes to close the question, once the operator answered in
    /// the chat.
    #[tokio::test]
    async fn the_word_of_an_ask_receipt_closes_the_question_through_answer() {
        let (_dir, session) = shared_session();
        let ask = AskTool {
            session: Arc::clone(&session),
            issued: AtomicU64::new(0),
        };
        let asked = run(&ask, json!({"question": "Tabs or spaces?"})).await;
        let receipt = text_of(&asked);
        assert!(
            receipt.starts_with(ASK_RECEIPT),
            "compaction knows it by its start: {receipt}"
        );
        assert!(
            receipt.contains("call answer with thread_or_message_id \"q-1\""),
            "{receipt}"
        );
        // What the session records of that call.
        record(&session, &asked_events("c", "Tabs or spaces?", asked.details.clone()));
        let tool = AnswerTool {
            session: Arc::clone(&session),
            replies_to_runs: true,
        };
        let out = run(&tool, json!({"text": "spaces", "thread_or_message_id": "q-1"})).await;
        assert!(!out.is_error, "{}", text_of(&out));
        assert_eq!(
            text_of(&out),
            "Recorded: the question is closed with the operator's answer."
        );
    }

    /// Some providers number their calls from one again every turn (`functions.ask:0`): each question still has a word of
    /// its own, so an answer never closes another one.
    #[tokio::test]
    async fn two_asks_with_the_same_call_id_have_words_of_their_own() {
        let (_dir, session) = shared_session();
        let tools = tools(Some(&session), true);
        let tool = |name: &str| tools.iter().find(|t| t.definition().name == name).unwrap();
        let mut words = Vec::new();
        for question in ["Tabs or spaces?", "Left or right?"] {
            let asked = run(tool("ask").as_ref(), json!({ "question": question })).await;
            let word = text_of(&asked)
                .split('"')
                .find(|part| part.starts_with("q-"))
                .unwrap()
                .to_owned();
            words.push(word);
            record(&session, &asked_events("c", question, asked.details));
        }
        assert_ne!(words[0], words[1]);
        let answered = lock(&session).chat_question(Some(&words[0])).unwrap().unwrap();
        assert_eq!(answered.text, "Tabs or spaces?");
    }

    #[tokio::test]
    async fn progress_needs_text() {
        let tool = ProgressTool;
        assert!(run(&tool, json!({})).await.is_error);
        let out = run(&tool, json!({"text": "tests pass", "track": "fix"})).await;
        assert_eq!(text_of(&out), "Progress recorded.");
    }
}
