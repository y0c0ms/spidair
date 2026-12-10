//! The tool end to end: schema, the no-UI and cancel paths, and a fake host answering over the channel.

use serde_json::{Value, json};
use spidair_ask::{Answer, AnswerKind, AskRequest, AskSender, tool};
use spidair_types::{CancelToken, Tool, ToolContext, ToolOutcome, ToolOutput};
use tokio::sync::mpsc;

fn args() -> Value {
    json!({"questions": [
        {"question": "Which library?", "header": "Lib", "options": [
            {"label": "chrono", "description": "Common"}, {"label": "time", "description": "Small"}]},
        {"question": "Which features?", "header": "Feat", "multiSelect": true, "options": [
            {"label": "A", "description": "a"}, {"label": "B", "description": "b"}]},
    ]})
}

fn context(cancel: CancelToken) -> ToolContext {
    ToolContext {
        cancel,
        ..ToolContext::default()
    }
}

async fn run(sender: AskSender, input: Value, cancel: CancelToken) -> spidair_types::Result<ToolOutcome> {
    tool(sender).execute("call-1".into(), input, context(cancel)).await
}

fn done(outcome: spidair_types::Result<ToolOutcome>) -> ToolOutput {
    match outcome {
        Ok(ToolOutcome::Done(output)) => output,
        other => panic!("expected a finished tool call, got {other:?}"),
    }
}

fn text(output: &ToolOutput) -> String {
    spidair_types::blocks_text(&output.content)
}

#[test]
fn definition_is_the_source_tool_and_schema() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let def = tool(tx).definition();
    assert_eq!(def.name, "ask_user_question");
    assert!(
        def.description
            .starts_with("Ask the user one or more structured questions during execution.")
    );
    assert!(def.description.ends_with("(not multiSelect)."));
    let params = def.parameters;
    assert_eq!(params["required"], json!(["questions"]));
    let questions = &params["properties"]["questions"];
    assert_eq!(
        (questions["minItems"].clone(), questions["maxItems"].clone()),
        (json!(1), json!(4))
    );
    let question = &questions["items"];
    assert_eq!(question["required"], json!(["question", "header", "options"]));
    assert_eq!(question["properties"]["header"]["maxLength"], json!(16));
    assert_eq!(question["properties"]["multiSelect"]["default"], json!(false));
    let options = &question["properties"]["options"];
    assert_eq!(
        (options["minItems"].clone(), options["maxItems"].clone()),
        (json!(2), json!(4))
    );
    let option = &options["items"]["properties"];
    assert_eq!(option["label"]["maxLength"], json!(60));
    assert!(option.get("preview").is_some());
    assert_eq!(options["items"]["required"], json!(["label", "description"]));
}

#[tokio::test]
async fn no_host_is_the_no_ui_error() {
    let (tx, rx) = mpsc::unbounded_channel::<AskRequest>();
    drop(rx);
    let output = done(run(tx, args(), CancelToken::new()).await);
    assert_eq!(
        text(&output),
        "Error: UI not available (running in non-interactive mode)"
    );
    assert_eq!(output.details.unwrap()["error"], json!("no_ui"));
}

#[tokio::test]
async fn host_dropping_the_reply_is_the_no_ui_error() {
    let (tx, mut rx) = mpsc::unbounded_channel::<AskRequest>();
    tokio::spawn(async move {
        let request = rx.recv().await.expect("request");
        drop(request.reply);
    });
    let output = done(run(tx, args(), CancelToken::new()).await);
    assert_eq!(
        text(&output),
        "Error: UI not available (running in non-interactive mode)"
    );
}

#[tokio::test]
async fn invalid_input_never_reaches_the_host() {
    let (tx, mut rx) = mpsc::unbounded_channel::<AskRequest>();
    let output = done(run(tx, json!({"questions": []}), CancelToken::new()).await);
    assert_eq!(text(&output), "Error: At least one question is required");
    assert!(output.details.is_some());
    assert!(rx.try_recv().is_err(), "the host must not see a rejected questionnaire");
}

#[tokio::test]
async fn abandoned_questionnaire_reads_as_decline() {
    let (tx, mut rx) = mpsc::unbounded_channel::<AskRequest>();
    tokio::spawn(async move {
        let request = rx.recv().await.expect("request");
        let _ = request.reply.send(None);
    });
    let output = done(run(tx, args(), CancelToken::new()).await);
    assert_eq!(text(&output), "User declined to answer questions");
    assert_eq!(output.details, Some(json!({"answers": [], "cancelled": true})));
}

#[tokio::test]
async fn host_answers_flow_back_as_the_envelope() {
    let (tx, mut rx) = mpsc::unbounded_channel::<AskRequest>();
    tokio::spawn(async move {
        let request = rx.recv().await.expect("request");
        assert_eq!(request.questionnaire.questions().len(), 2);
        assert!(request.questionnaire.questions()[1].multi_select);
        let answers = vec![
            Answer {
                question_index: 0,
                question: "Which library?".into(),
                kind: AnswerKind::Custom,
                answer: Some("jiff".into()),
                selected: vec![],
                notes: None,
                preview: None,
            },
            Answer {
                question_index: 1,
                question: "Which features?".into(),
                kind: AnswerKind::Multi,
                answer: None,
                selected: vec!["A".into(), "B".into()],
                notes: None,
                preview: None,
            },
        ];
        let _ = request.reply.send(Some(answers));
    });
    let output = done(run(tx, args(), CancelToken::new()).await);
    assert_eq!(
        text(&output),
        "User has answered your questions: \"Which library?\"=\"jiff\". \"Which features?\"=\"A, B\". \
         You can now continue with the user's answers in mind."
    );
    let details = output.details.unwrap();
    assert_eq!(details["cancelled"], json!(false));
    assert_eq!(details["answers"][0]["kind"], json!("custom"));
    assert_eq!(details["answers"][1]["selected"], json!(["A", "B"]));
    assert!(details.get("unanswered").is_none());
}

#[tokio::test]
async fn partial_reply_names_the_blank_questions() {
    let (tx, mut rx) = mpsc::unbounded_channel::<AskRequest>();
    tokio::spawn(async move {
        let request = rx.recv().await.expect("request");
        let answer = Answer {
            question_index: 1,
            question: "Which features?".into(),
            kind: AnswerKind::Option,
            answer: Some("A".into()),
            selected: vec![],
            notes: None,
            preview: None,
        };
        let _ = request.reply.send(Some(vec![answer]));
    });
    let output = done(run(tx, args(), CancelToken::new()).await);
    assert!(
        text(&output)
            .ends_with("unanswered: \"Which library?\". You can now continue with the user's answers in mind.")
    );
    assert_eq!(output.details.unwrap()["unanswered"], json!([0]));
}

#[tokio::test]
async fn cancelling_the_call_aborts_while_waiting() {
    let (tx, mut rx) = mpsc::unbounded_channel::<AskRequest>();
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        let _held = rx.recv().await;
        stop.cancel();
        std::future::pending::<()>().await;
    });
    let outcome = run(tx, args(), cancel).await;
    assert!(matches!(outcome, Err(spidair_types::Error::Aborted)));
}
