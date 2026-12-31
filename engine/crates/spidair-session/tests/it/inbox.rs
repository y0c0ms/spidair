//! The inbox: capture from the agent's events (busy vs idle, explicit answers, follow-ups, questions with defaults,
//! progress), the unread counts and the round trip through the session file.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::common::temp_dir;

use serde_json::{Value, json};
use spidair_session::{
    CLOSED_CHAT, CLOSED_DISMISSED, CLOSED_OLD, CLOSED_RUN_ENDED, CLOSED_WENT_ON, ChatReply, Entry, InboxItem, ItemKind,
    RunRef, Session, Speaker, ask_handle, save_event,
};
use spidair_types::{
    AgentEvent, AssistantMessage, ContentBlock, Extra, Message, StopReason, ToolCall, ToolResultMessage, UserContent,
    UserMessage,
};

/// The events of one run, fed to the session in order.
fn run_start() -> AgentEvent {
    AgentEvent::AgentStart
}

fn run_end() -> Vec<AgentEvent> {
    vec![
        AgentEvent::AgentEnd { messages: Vec::new() },
        AgentEvent::AgentSettled { aborted: false },
    ]
}

fn message(message: Message) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(message),
    }
}

fn user(text: &str, at: u64) -> AgentEvent {
    message(Message::User(UserMessage {
        content: UserContent::Text(text.to_owned()),
        timestamp: at,
        extra: Extra::new(),
    }))
}

fn assistant(text: &str, calls: Vec<ToolCall>) -> AgentEvent {
    let mut content = Vec::new();
    if !text.is_empty() {
        content.push(ContentBlock::text(text));
    }
    content.extend(calls.into_iter().map(ContentBlock::ToolCall));
    message(Message::Assistant(AssistantMessage {
        content,
        timestamp: 1,
        stop_reason: StopReason::Stop,
        ..Default::default()
    }))
}

fn tool_result(call: &str, name: &str, text: &str, details: Option<Value>, is_error: bool) -> AgentEvent {
    message(Message::ToolResult(ToolResultMessage {
        tool_call_id: call.to_owned(),
        tool_name: name.to_owned(),
        content: vec![ContentBlock::text(text)],
        details,
        is_error,
        timestamp: 1,
        ..ToolResultMessage::default()
    }))
}

fn call(id: &str, name: &str, args: Value) -> ToolCall {
    ToolCall::new(id, name, args)
}

fn feed(session: &mut Session, events: &[AgentEvent]) {
    for event in events {
        save_event(session, event).unwrap();
    }
}

fn fresh(name: &str) -> (Session, std::path::PathBuf) {
    let dir = temp_dir().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let session = Session::create(&dir, &dir).unwrap();
    let path = session.path().to_owned();
    (session, path)
}

fn threads(session: &Session) -> Vec<spidair_session::Thread> {
    session
        .inbox_items(Some(ItemKind::Thread))
        .unwrap()
        .into_iter()
        .filter_map(|i| match i {
            InboxItem::Thread(t) => Some(t),
            _ => None,
        })
        .collect()
}

fn texts(thread: &spidair_session::Thread) -> Vec<(Speaker, String)> {
    thread.items.iter().map(|l| (l.from, l.text.clone())).collect()
}

#[test]
fn idle_prompts_create_no_thread() {
    let (mut s, _) = fresh("inbox-idle");
    let mut events = vec![run_start(), user("hi", 10), assistant("hello", vec![])];
    events.extend(run_end());
    feed(&mut s, &events);
    assert_eq!(threads(&s), Vec::new());
    assert_eq!(s.inbox_counts().unwrap().total(), 0);
}

#[test]
fn a_message_sent_while_busy_opens_a_thread_and_the_reply_is_its_me_line() {
    let (mut s, _) = fresh("inbox-busy");
    let mut events = vec![
        run_start(),
        user("start the build", 10),
        assistant("working on it", vec![call("c1", "bash", json!({}))]),
        user("is the cache warm?", 20),
        assistant("yes, it is warm", vec![]),
    ];
    events.extend(run_end());
    feed(&mut s, &events);
    let all = threads(&s);
    assert_eq!(all.len(), 1);
    let t = &all[0];
    assert_eq!(
        texts(t),
        [
            (Speaker::You, "is the cache warm?".to_owned()),
            (Speaker::Me, "yes, it is warm".to_owned())
        ]
    );
    let source = t.items[1].source.clone().unwrap();
    assert!(matches!(s.entry(&source).unwrap(), Entry::Message(m) if matches!(m.message, Message::Assistant(_))));
    assert_eq!(t.items[0].at, 20);
    // The thread's last line is the agent's and it is not done: one unread.
    assert_eq!(s.inbox_counts().unwrap().threads, 1);
}

#[test]
fn two_messages_in_one_run_extend_the_thread_and_a_later_run_opens_another() {
    let (mut s, _) = fresh("inbox-extend");
    let mut events = vec![
        run_start(),
        user("go", 1),
        assistant("step one", vec![]),
        user("first note", 2),
        user("second note", 3),
        assistant("noted both", vec![]),
    ];
    events.extend(run_end());
    events.push(run_start());
    events.push(user("next run", 4));
    events.push(assistant("ok", vec![]));
    events.push(user("late note", 5));
    events.push(assistant("also noted", vec![]));
    events.extend(run_end());
    feed(&mut s, &events);
    let all = threads(&s);
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].items.len(), 3, "{:?}", texts(&all[0]));
    assert_eq!(all[1].items.len(), 2, "{:?}", texts(&all[1]));
}

#[test]
fn an_explicit_answer_wins_over_the_automatic_reply_in_either_order() {
    let (mut s, _) = fresh("inbox-explicit");
    // The automatic reply is written first, then the answer tool's result replaces it.
    let mut events = vec![
        run_start(),
        user("hi", 0),
        assistant("noted", vec![]),
        user("which db?", 1),
        assistant("auto guess", vec![call("a1", "answer", json!({"text": "postgres"}))]),
        tool_result("a1", "answer", "Answer sent", None, false),
    ];
    events.extend(run_end());
    feed(&mut s, &events);
    let t = threads(&s).remove(0);
    assert_eq!(
        texts(&t),
        [
            (Speaker::You, "which db?".to_owned()),
            (Speaker::Me, "postgres".to_owned())
        ]
    );
    assert!(t.items[1].explicit);
    assert_eq!(t.items[1].source, None);

    // The explicit answer comes first; a later automatic text is dropped.
    let (mut s, _) = fresh("inbox-explicit-first");
    let mut events = vec![
        run_start(),
        user("hi", 0),
        assistant("noted", vec![]),
        user("which db?", 1),
        assistant("", vec![call("a1", "answer", json!({"text": "postgres"}))]),
        tool_result("a1", "answer", "Answer sent", None, false),
        assistant("so I will use postgres", vec![]),
    ];
    events.extend(run_end());
    feed(&mut s, &events);
    let t = threads(&s).remove(0);
    assert_eq!(
        texts(&t),
        [
            (Speaker::You, "which db?".to_owned()),
            (Speaker::Me, "postgres".to_owned())
        ]
    );
}

#[test]
fn an_answer_has_a_thread_only_while_one_is_open() {
    let (mut s, _) = fresh("inbox-answer-open");
    assert!(
        !s.has_thread_for_answer(None).unwrap(),
        "no thread before any busy message"
    );
    // The message after the run's first assistant turn is busy, so it opens the thread.
    let mut events = vec![
        run_start(),
        user("first", 1),
        assistant("", vec![]),
        user("busy question", 2),
        assistant("", vec![]),
    ];
    events.extend(run_end());
    feed(&mut s, &events);
    assert!(s.has_thread_for_answer(None).unwrap());
    let id = threads(&s).remove(0).id;
    assert!(s.has_thread_for_answer(Some(&id)).unwrap());
    assert!(!s.has_thread_for_answer(Some("no-such-thread")).unwrap());
    s.mark_done(&id).unwrap();
    assert!(
        !s.has_thread_for_answer(None).unwrap(),
        "a done thread takes no latest answer"
    );
}

#[test]
fn the_answer_tool_names_its_thread_by_id_or_takes_the_latest_open_one() {
    let (mut s, _) = fresh("inbox-answer-target");
    // One thread per run: the older one and the newer one, both open.
    for (first, busy) in [("first", "older question"), ("second", "newer question")] {
        let mut events = vec![
            run_start(),
            user(first, 1),
            assistant("", vec![]),
            user(busy, 2),
            assistant("", vec![]),
        ];
        events.extend(run_end());
        feed(&mut s, &events);
    }
    let all = threads(&s);
    assert_eq!(all.len(), 2);
    let message_id = all[0].items[0].source.clone().unwrap();
    // Answer by the message id of the first line.
    let answer = vec![
        run_start(),
        assistant(
            "",
            vec![call(
                "x",
                "answer",
                json!({"thread_or_message_id": message_id, "text": "by message"}),
            )],
        ),
        tool_result("x", "answer", "sent", None, false),
    ];
    feed(&mut s, &answer);
    let t = threads(&s);
    assert_eq!(t[0].items.last().unwrap().text, "by message");
    assert_eq!(t[1].items.last().unwrap().text, "newer question");
    // With no id it is the latest open thread.
    let answer = vec![
        run_start(),
        assistant("", vec![call("y", "answer", json!({"text": "to the latest"}))]),
        tool_result("y", "answer", "sent", None, false),
    ];
    feed(&mut s, &answer);
    let t = threads(&s);
    assert_eq!(t[0].items.last().unwrap().text, "by message");
    assert_eq!(t[1].items.last().unwrap().text, "to the latest");
}

#[test]
fn a_reply_with_the_chip_joins_its_thread_even_when_idle() {
    let (mut s, _) = fresh("inbox-reply");
    let mut events = vec![
        run_start(),
        user("q", 1),
        assistant("", vec![]),
        user("q2", 2),
        assistant("a1", vec![]),
    ];
    events.extend(run_end());
    feed(&mut s, &events);
    let id = threads(&s).remove(0).id;
    s.continue_thread(&id).unwrap();
    let mut events = vec![run_start(), user("follow-up", 9), assistant("a2", vec![])];
    events.extend(run_end());
    feed(&mut s, &events);
    let all = threads(&s);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].items.last().unwrap().text, "a2");
    assert_eq!(all[0].items.len(), 4, "{:?}", texts(&all[0]));
    // A done thread does not take the reply: a new one opens.
    s.mark_done(&id).unwrap();
    s.continue_thread(&id).unwrap();
    let mut events = vec![run_start(), user("after done", 10), assistant("a3", vec![])];
    events.extend(run_end());
    feed(&mut s, &events);
    let all = threads(&s);
    assert_eq!(all.len(), 2, "a reply to a done thread opens a new one");
    assert_eq!(all[1].items[0].text, "after done");
}

#[test]
fn ask_does_not_block_and_its_default_is_taken_when_the_run_settles() {
    let (mut s, _) = fresh("inbox-ask");
    let ask_args = json!({"question": "Ship now?", "options": ["yes", "no"], "default": "no", "recommended": "yes"});
    let mut events = vec![
        run_start(),
        user("release", 1),
        assistant("", vec![call("q1", "ask", ask_args)]),
        tool_result("q1", "ask", "Question recorded", None, false),
        assistant("continuing with the checks", vec![]),
    ];
    events.extend(run_end());
    feed(&mut s, &events);
    let questions: Vec<_> = s
        .inbox_items(Some(ItemKind::Question))
        .unwrap()
        .into_iter()
        .filter_map(|i| match i {
            InboxItem::Question(q) => Some(q),
            _ => None,
        })
        .collect();
    assert_eq!(questions.len(), 1);
    let q = &questions[0];
    assert_eq!(q.text, "Ship now?");
    assert_eq!(q.options, ["yes", "no"]);
    assert_eq!(q.recommended.as_deref(), Some("yes"));
    assert_eq!(q.answer.as_deref(), Some("no"), "the default was taken at settle");
    assert!(q.by_default);
    assert_eq!(
        s.inbox_counts().unwrap().questions,
        0,
        "answered by default: not unread"
    );
}

fn questions_of(session: &Session) -> Vec<spidair_session::Question> {
    session
        .inbox_items(Some(ItemKind::Question))
        .unwrap()
        .into_iter()
        .filter_map(|i| match i {
            InboxItem::Question(q) => Some(q),
            _ => None,
        })
        .collect()
}

/// The subagent run `worker` asked "Should the new file be named alpha or beta?" (the question the Inbox shows from it).
fn worker_question(session: &mut Session) -> String {
    session
        .record_run_question(
            RunRef {
                id: "run-1".to_owned(),
                agent: "worker".to_owned(),
            },
            "Should the new file be named alpha or beta?".to_owned(),
            vec!["alpha".to_owned(), "beta".to_owned()],
            None,
            None,
        )
        .unwrap();
    questions_of(session)[0].id.clone()
}

#[test]
fn an_ask_repeating_a_run_question_links_to_it_instead_of_adding_one() {
    let (mut s, _) = fresh("inbox-run-ask-linked");
    let asked_by_run = worker_question(&mut s);
    // The parent wakes when the run ends and asks the same question again, its text only differently spaced and cased.
    let ask_args = json!({"question": "  should the new file be named  alpha OR beta ", "options": ["alpha", "beta"]});
    let mut events = vec![
        run_start(),
        user("name it", 1),
        assistant("", vec![call("q1", "ask", ask_args)]),
        tool_result("q1", "ask", "Question recorded", None, false),
        assistant("waiting for the name", vec![]),
    ];
    events.extend(run_end());
    feed(&mut s, &events);
    let questions = questions_of(&s);
    assert_eq!(questions.len(), 1, "one item for both sources: {questions:?}");
    let q = &questions[0];
    assert_eq!(q.id, asked_by_run);
    assert_eq!(
        q.run.as_ref().map(|r| r.agent.as_str()),
        Some("worker"),
        "the run stays the source"
    );
    assert!(q.also_asked, "the agent's own ask is shown with it");
    assert_eq!(s.inbox_counts().unwrap().questions, 1, "still one unread question");
    let text = s.answer_question(&q.id, "alpha").unwrap();
    assert!(text.contains("alpha"), "{text}");
    assert_eq!(
        s.question_run(&q.id).unwrap().map(|r| r.id),
        Some("run-1".to_owned()),
        "the answer replies to the run"
    );
}

#[test]
fn an_ask_of_another_question_is_its_own_item_and_an_answered_run_question_is_not_linked() {
    let (mut s, _) = fresh("inbox-run-ask-other");
    let first = worker_question(&mut s);
    let other = json!({"question": "Should the file be in src or lib?"});
    let mut events = vec![
        run_start(),
        user("where", 1),
        assistant("", vec![call("q1", "ask", other)]),
        tool_result("q1", "ask", "Question recorded", None, false),
    ];
    events.extend(run_end());
    feed(&mut s, &events);
    let questions = questions_of(&s);
    assert_eq!(questions.len(), 2, "a different question is listed on its own");
    assert!(questions.iter().all(|q| !q.also_asked), "{questions:?}");
    s.answer_question(&first, "beta").unwrap();
    let again = json!({"question": "Should the new file be named alpha or beta?"});
    let mut events = vec![
        run_start(),
        user("again", 2),
        assistant("", vec![call("q2", "ask", again)]),
        tool_result("q2", "ask", "Question recorded", None, false),
    ];
    events.extend(run_end());
    feed(&mut s, &events);
    assert_eq!(questions_of(&s).len(), 3, "an answered run question is not linked to");
}

#[test]
fn an_operator_answer_before_settle_wins_over_the_default() {
    let (mut s, _) = fresh("inbox-ask-answered");
    feed(
        &mut s,
        &[
            run_start(),
            user("release", 1),
            assistant(
                "",
                vec![call(
                    "q1",
                    "ask",
                    json!({"question": "Ship?", "options": ["yes", "no"], "default": "no"}),
                )],
            ),
            tool_result("q1", "ask", "recorded", None, false),
        ],
    );
    let id = s.inbox_items(Some(ItemKind::Question)).unwrap()[0].id().to_owned();
    assert_eq!(s.inbox_counts().unwrap().questions, 1);
    let text = s.answer_question(&id, "yes").unwrap();
    assert!(text.starts_with("Ship?"), "{text}");
    assert!(text.ends_with("Answer: yes"), "{text}");
    assert!(
        s.answer_question(&id, "no").is_err(),
        "a second operator answer is refused"
    );
    feed(
        &mut s,
        &[
            AgentEvent::AgentEnd { messages: Vec::new() },
            AgentEvent::AgentSettled { aborted: false },
        ],
    );
    let q = s.inbox_items(Some(ItemKind::Question)).unwrap().remove(0);
    let InboxItem::Question(q) = q else {
        panic!("a question")
    };
    assert_eq!(q.answer.as_deref(), Some("yes"));
    assert!(!q.by_default);
}

#[test]
fn an_aborted_run_takes_no_default() {
    let (mut s, _) = fresh("inbox-ask-aborted");
    feed(
        &mut s,
        &[
            run_start(),
            user("release", 1),
            assistant(
                "",
                vec![call(
                    "q1",
                    "ask",
                    json!({"question": "Ship?", "options": ["yes", "no"], "default": "no"}),
                )],
            ),
            tool_result("q1", "ask", "recorded", None, false),
            AgentEvent::AgentEnd { messages: Vec::new() },
            AgentEvent::AgentSettled { aborted: true },
        ],
    );
    assert_eq!(
        s.inbox_counts().unwrap().questions,
        1,
        "an aborted run leaves it unanswered"
    );
}

#[test]
fn progress_is_recorded_and_unread_until_seen() {
    let (mut s, _) = fresh("inbox-progress");
    let mut events = vec![
        run_start(),
        user("fix it", 1),
        assistant(
            "",
            vec![call("p1", "progress", json!({"text": "tests pass", "track": "fix"}))],
        ),
        tool_result("p1", "progress", "Progress recorded.", None, false),
    ];
    events.extend(run_end());
    feed(&mut s, &events);
    let progress = s.inbox_items(Some(ItemKind::Progress)).unwrap();
    assert_eq!(progress.len(), 1);
    let InboxItem::Progress(p) = &progress[0] else {
        panic!("progress")
    };
    assert_eq!(p.text, "tests pass");
    assert_eq!(p.track.as_deref(), Some("fix"));
    assert_eq!(s.inbox_counts().unwrap().progress, 1);
    s.mark_seen(&p.id.clone()).unwrap();
    assert_eq!(s.inbox_counts().unwrap().progress, 0);
    assert!(s.mark_done(&p.id.clone()).is_err(), "progress is seen, not done");
}

#[test]
fn a_milestone_a_subagent_run_reports_is_recorded_with_its_run() {
    let (mut s, _) = fresh("inbox-run-progress");
    let run = RunRef {
        id: "run-1".to_owned(),
        agent: "worker".to_owned(),
    };
    s.record_run_progress(
        run.clone(),
        "half of the files are done".to_owned(),
        Some("files".to_owned()),
    )
    .unwrap();
    let progress = s.inbox_items(Some(ItemKind::Progress)).unwrap();
    let [InboxItem::Progress(p)] = progress.as_slice() else {
        panic!("one milestone: {progress:?}")
    };
    assert_eq!(p.text, "half of the files are done");
    assert_eq!((p.track.as_deref(), p.run.as_ref()), (Some("files"), Some(&run)));
    assert_eq!(s.inbox_counts().unwrap().progress, 1, "unread until it is seen");
}

/// A question the guard could not put to the operator is an unanswered Question of the session's own agent, with no run.
#[test]
fn a_guard_question_in_away_mode_is_an_unanswered_question() {
    let (mut s, _) = fresh("inbox-guard-question");
    s.record_question("The command guard blocked `dd if=x of=/dev/sda` (dd.device-write). Nobody could answer.".into())
        .unwrap();
    let questions = s.inbox_items(Some(ItemKind::Question)).unwrap();
    let [InboxItem::Question(q)] = questions.as_slice() else {
        panic!("one question: {questions:?}")
    };
    assert!(q.text.contains("dd.device-write"), "{}", q.text);
    assert!(q.run.is_none() && q.answer.is_none() && !q.done);
    assert_eq!(s.inbox_counts().unwrap().questions, 1);
}

#[test]
fn a_question_answered_in_the_dialog_is_recorded_done() {
    let (mut s, _) = fresh("inbox-dialog");
    let args = json!({"questions": [
        {"question": "Which branch?", "header": "b", "options": [{"label": "main", "description": ""}, {"label": "dev", "description": ""}]},
        {"question": "Tests?", "header": "t", "options": [{"label": "all", "description": ""}]},
    ]});
    let details = json!({"answers": [
        {"questionIndex": 0, "question": "Which branch?", "kind": "option", "answer": "dev"},
    ], "cancelled": false});
    feed(
        &mut s,
        &[
            run_start(),
            user("go", 1),
            assistant("", vec![call("d1", "ask_user_question", args)]),
            tool_result("d1", "ask_user_question", "answered", Some(details), false),
        ],
    );
    let questions = s.inbox_items(Some(ItemKind::Question)).unwrap();
    assert_eq!(questions.len(), 2);
    let InboxItem::Question(first) = &questions[0] else {
        panic!("question")
    };
    assert_eq!(first.answer.as_deref(), Some("dev"));
    assert_eq!(first.options, ["main", "dev"]);
    assert!(first.done);
    let InboxItem::Question(second) = &questions[1] else {
        panic!("question")
    };
    assert_eq!(second.answer, None);
    assert_eq!(
        s.inbox_counts().unwrap().questions,
        0,
        "dialog questions are not unread"
    );
}

#[test]
fn unread_counts_follow_done_and_seen() {
    let (mut s, _) = fresh("inbox-counts");
    let mut events = vec![
        run_start(),
        user("a", 1),
        assistant("reply a", vec![]),
        user("b", 2),
        assistant("reply b", vec![]),
    ];
    events.extend(run_end());
    events.push(run_start());
    events.push(user("c", 3));
    events.push(assistant("", vec![call("q", "ask", json!({"question": "Pick?"}))]));
    events.push(tool_result("q", "ask", "recorded", None, false));
    events.push(assistant("", vec![call("p", "progress", json!({"text": "one"}))]));
    events.push(tool_result("p", "progress", "ok", None, false));
    events.push(assistant("ok", vec![]));
    events.extend(run_end());
    feed(&mut s, &events);
    let counts = s.inbox_counts().unwrap();
    assert_eq!(
        (counts.threads, counts.questions, counts.progress, counts.total()),
        (1, 1, 1, 3)
    );
    let all = threads(&s);
    s.mark_done(&all[0].id.clone()).unwrap();
    let qid = s.inbox_items(Some(ItemKind::Question)).unwrap()[0].id().to_owned();
    s.mark_done(&qid).unwrap();
    let counts = s.inbox_counts().unwrap();
    assert_eq!((counts.threads, counts.questions, counts.progress), (0, 0, 1));
    assert_eq!(
        s.inbox_items(Some(ItemKind::Thread)).unwrap().len(),
        1,
        "done items stay listed"
    );
}

#[test]
fn reply_attachment_has_the_question_and_the_earlier_answer() {
    let (mut s, _) = fresh("inbox-attachment");
    let mut events = vec![
        run_start(),
        user("hi", 0),
        assistant("hello", vec![]),
        user("which cache dir?", 1),
        assistant("the old one", vec![]),
    ];
    events.extend(run_end());
    feed(&mut s, &events);
    let id = threads(&s).remove(0).id;
    assert_eq!(
        s.reply_attachment(&id).unwrap().as_deref(),
        Some("Re: which cache dir?\nEarlier answer: the old one")
    );
    assert_eq!(s.reply_attachment("missing").unwrap(), None);
}

#[test]
fn inbox_items_survive_a_reopen_of_the_file() {
    let (mut s, path) = fresh("inbox-persist");
    let mut events = vec![
        run_start(),
        user("first", 1),
        assistant("", vec![]),
        user("second", 2),
        assistant("second reply", vec![]),
    ];
    events.extend(run_end());
    events.push(run_start());
    events.push(assistant("", vec![call("p", "progress", json!({"text": "milestone"}))]));
    events.push(tool_result("p", "progress", "ok", None, false));
    events.push(assistant("", vec![]));
    events.extend(run_end());
    feed(&mut s, &events);
    let before = s.inbox_items(None).unwrap();
    let counts = s.inbox_counts().unwrap();
    drop(s);
    let reopened = Session::open(&path).unwrap();
    assert_eq!(reopened.inbox_items(None).unwrap(), before);
    assert_eq!(reopened.inbox_counts().unwrap(), counts);
    assert_eq!(before.len(), 2);
}

#[test]
fn a_pending_thread_takes_the_next_assistant_text_of_a_later_run() {
    let (mut s, _) = fresh("inbox-pending-carry");
    let mut events = vec![run_start(), assistant("", vec![]), user("q", 1)];
    events.extend(run_end());
    events.extend([run_start(), assistant("the reply", vec![])]);
    events.extend(run_end());
    feed(&mut s, &events);
    let t = threads(&s).remove(0);
    assert_eq!(
        texts(&t),
        [(Speaker::You, "q".to_owned()), (Speaker::Me, "the reply".to_owned())]
    );
}

#[test]
fn a_tool_result_that_arrives_after_its_run_ended_matches_no_call() {
    let (mut s, _) = fresh("inbox-late-result");
    let mut events = vec![
        run_start(),
        assistant("", vec![]),
        user("which db?", 1),
        assistant("", vec![call("a1", "answer", json!({"text": "postgres"}))]),
    ];
    events.extend(run_end());
    events.push(tool_result("a1", "answer", "Answer sent", None, false));
    feed(&mut s, &events);
    let t = threads(&s).remove(0);
    assert_eq!(texts(&t), [(Speaker::You, "which db?".to_owned())]);
}

#[test]
fn a_run_start_drops_the_questions_an_earlier_run_left_unsettled() {
    let (mut s, _) = fresh("inbox-ask-unsettled");
    let ask_args = json!({"question": "Ship now?", "default": "no"});
    let mut events = vec![
        run_start(),
        assistant("", vec![call("q1", "ask", ask_args)]),
        tool_result("q1", "ask", "Question recorded", None, false),
    ];
    events.push(AgentEvent::AgentEnd { messages: Vec::new() });
    feed(&mut s, &events);
    feed(&mut s, &[run_start(), AgentEvent::AgentSettled { aborted: false }]);
    let InboxItem::Question(q) = s.inbox_items(Some(ItemKind::Question)).unwrap().remove(0) else {
        panic!("a question")
    };
    assert_eq!(
        q.answer, None,
        "the next run's settle does not take the earlier run's default"
    );
}

#[test]
fn answering_one_thread_keeps_the_automatic_reply_of_another_pending_thread() {
    let (mut s, _) = fresh("inbox-answer-pending");
    feed(
        &mut s,
        &[
            run_start(),
            assistant("", vec![]),
            user("b question", 1),
            assistant("", vec![]),
        ],
    );
    let b = threads(&s).remove(0).id;
    s.mark_done(&b).unwrap();
    // The next busy message opens thread A, which is now the pending one.
    feed(
        &mut s,
        &[
            user("a question", 2),
            assistant(
                "",
                vec![call("x", "answer", json!({"thread_or_message_id": b, "text": "for b"}))],
            ),
            tool_result("x", "answer", "sent", None, false),
            assistant("auto for a", vec![]),
        ],
    );
    let all = threads(&s);
    assert_eq!(all.len(), 2);
    assert_eq!(
        texts(&all[1]),
        [
            (Speaker::You, "a question".to_owned()),
            (Speaker::Me, "auto for a".to_owned())
        ],
        "answering B did not clear A's pending reply"
    );
    assert_eq!(texts(&all[0]).last(), Some(&(Speaker::Me, "for b".to_owned())));
}

#[test]
fn a_second_answer_after_the_same_message_is_added_not_replacing_the_first() {
    let (mut s, _) = fresh("inbox-two-answers");
    let mut events = vec![
        run_start(),
        assistant("", vec![]),
        user("which db?", 1),
        assistant("", vec![call("a1", "answer", json!({"text": "postgres"}))]),
        tool_result("a1", "answer", "Answer sent", None, false),
        assistant("", vec![call("a2", "answer", json!({"text": "mysql"}))]),
        tool_result("a2", "answer", "Answer sent", None, false),
    ];
    events.extend(run_end());
    feed(&mut s, &events);
    let t = threads(&s).remove(0);
    assert_eq!(
        texts(&t),
        [
            (Speaker::You, "which db?".to_owned()),
            (Speaker::Me, "postgres".to_owned()),
            (Speaker::Me, "mysql".to_owned())
        ]
    );
}

const DAY: u64 = 24 * 60 * 60 * 1000;

fn run_ref(id: &str) -> RunRef {
    RunRef {
        id: id.to_owned(),
        agent: "worker".to_owned(),
    }
}

fn run_asks(session: &mut Session, run: &str, text: &str) {
    session
        .record_run_question(run_ref(run), text.to_owned(), Vec::new(), None, None)
        .unwrap();
}

/// The text and the reason of every question, in the order written: `None` for one that waits.
fn closings(session: &Session) -> Vec<(String, Option<String>)> {
    questions_of(session).into_iter().map(|q| (q.text, q.closed)).collect()
}

fn closed(text: &str, why: &str) -> (String, Option<String>) {
    (text.to_owned(), Some(why.to_owned()))
}

fn waits(text: &str) -> (String, Option<String>) {
    (text.to_owned(), None)
}

/// The agent asks `question` with `ask` in call `id`, in a run that goes on to its end.
fn agent_asks(session: &mut Session, id: &str, question: &str) {
    let mut events = vec![
        run_start(),
        user("go", 1),
        assistant("", vec![call(id, "ask", json!({"question": question}))]),
        tool_result(
            id,
            "ask",
            "Question recorded",
            Some(json!({"handle": format!("q-{id}")})),
            false,
        ),
        assistant("I go on meanwhile", vec![]),
    ];
    events.extend(run_end());
    feed(session, &events);
}

#[test]
fn a_question_of_a_run_that_takes_no_reply_closes_and_the_others_wait() {
    let (mut s, path) = fresh("inbox-stale-runs");
    run_asks(&mut s, "run-dead", "from a run that ended?");
    run_asks(&mut s, "run-live", "from a run that waits?");
    agent_asks(&mut s, "toolu_1", "from the agent?");
    assert_eq!(s.waiting_question_runs().unwrap(), ["run-dead", "run-live"]);
    let now = questions_of(&s)[0].asked_at + 30 * DAY;
    assert_eq!(s.close_stale_questions(now, &|run| run == "run-live").unwrap(), 1);
    assert_eq!(
        closings(&s),
        [
            closed("from a run that ended?", CLOSED_RUN_ENDED),
            waits("from a run that waits?"),
            waits("from the agent?"),
        ]
    );
    assert_eq!(s.inbox_counts().unwrap().questions, 2, "a closed one is not counted");
    assert_eq!(
        s.close_stale_questions(now, &|run| run == "run-live").unwrap(),
        0,
        "once"
    );
    // It is read again as closed, and takes no answer.
    let again = Session::open(&path).unwrap();
    assert_eq!(closings(&again)[0], closed("from a run that ended?", CLOSED_RUN_ENDED));
    let id = questions_of(&s)[0].id.clone();
    let refused = s.answer_question(&id, "late").unwrap_err().to_string();
    assert!(refused.contains("is closed: its run ended"), "{refused}");
}

#[test]
fn a_run_question_the_agent_asked_too_waits_when_the_run_ends() {
    let (mut s, _) = fresh("inbox-stale-also");
    run_asks(&mut s, "run-dead", "Which name?");
    agent_asks(&mut s, "toolu_again", "which name");
    assert_eq!(s.close_stale_questions(u64::MAX, &|_| false).unwrap(), 0);
    let q = &questions_of(&s)[0];
    assert!(q.also_asked && q.waits());
    assert_eq!(
        q.handle.as_deref(),
        Some("q-toolu_again"),
        "the agent can close it by its word"
    );
}

#[test]
fn a_guard_notice_waits_a_day_also_one_an_older_spidair_wrote() {
    let (mut s, _) = fresh("inbox-stale-notice");
    s.record_question("The command guard blocked bash `x`".to_owned())
        .unwrap();
    assert!(questions_of(&s)[0].notice);
    let asked = questions_of(&s)[0].asked_at;
    assert_eq!(s.close_stale_questions(asked + DAY - 1, &|_| true).unwrap(), 0);
    assert_eq!(s.close_stale_questions(asked + DAY, &|_| true).unwrap(), 1);
    assert_eq!(closings(&s), [closed("The command guard blocked bash `x`", CLOSED_OLD)]);
}

#[test]
fn an_older_notice_is_known_by_its_words_and_a_question_by_its_handle() {
    let old = |text: &str| {
        let item: InboxItem = serde_json::from_value(json!({
            "kind": "question", "id": "a", "text": text, "askedAt": 1
        }))
        .unwrap();
        let InboxItem::Question(q) = item else {
            panic!("a question")
        };
        q
    };
    for text in [
        "The command guard blocked bash `rm -rf /` (rm.root: it deletes everything) and did not run it: away mode is on, \
         so nobody could answer. Ask the user when they are back, or ask them to run it.",
        "A write call did not run. The user denied it.",
    ] {
        assert!(old(text).is_notice(), "{text}");
    }
    for text in [
        "Should the command guard block this?",
        "A new file or the old one?",
        "Why did A call did not run",
    ] {
        assert!(!old(text).is_notice(), "{text}");
    }
    // What the agent asked itself is a question, whatever its words.
    let (mut s, _) = fresh("inbox-ask-like-notice");
    agent_asks(&mut s, "toolu_9", "The command guard blocked my test: may I run it?");
    assert!(!questions_of(&s)[0].is_notice());
}

#[test]
fn a_run_that_goes_on_to_its_end_leaves_its_guard_notices_behind() {
    for aborted in [false, true] {
        let (mut s, _) = fresh(if aborted {
            "inbox-notice-abort"
        } else {
            "inbox-notice-on"
        });
        feed(&mut s, &[run_start(), user("go", 1), assistant("trying", vec![])]);
        s.record_question("The command guard blocked bash `x`".to_owned())
            .unwrap();
        feed(
            &mut s,
            &[
                assistant("done another way", vec![]),
                AgentEvent::AgentEnd { messages: Vec::new() },
                AgentEvent::AgentSettled { aborted },
            ],
        );
        let q = &questions_of(&s)[0];
        if aborted {
            assert!(q.waits(), "a stopped run did not go on");
        } else {
            assert_eq!(q.closed.as_deref(), Some(CLOSED_WENT_ON));
        }
    }
}

#[test]
fn the_answer_tool_closes_the_question_the_operator_answered_in_the_chat() {
    let (mut s, _) = fresh("inbox-chat-answer");
    agent_asks(&mut s, "toolu_01", "Tabs or spaces?");
    let handle = "q-toolu_01";
    assert!(s.chat_question(Some(handle)).unwrap().is_some());
    assert!(s.chat_question(Some("q-other")).unwrap().is_none());
    assert!(s.chat_question(None).unwrap().is_none(), "never guessed");
    let mut events = vec![
        run_start(),
        user("spaces, please", 2),
        assistant(
            "",
            vec![call(
                "toolu_2",
                "answer",
                json!({"text": "spaces", "thread_or_message_id": handle}),
            )],
        ),
        tool_result("toolu_2", "answer", "Recorded", None, false),
    ];
    events.extend(run_end());
    feed(&mut s, &events);
    let q = &questions_of(&s)[0];
    assert_eq!(q.answer.as_deref(), Some("spaces"));
    assert_eq!(q.closed.as_deref(), Some(CLOSED_CHAT));
    assert!(q.done && q.answered_at.is_some() && s.chat_question(Some(handle)).unwrap().is_none());
    assert_eq!(s.take_chat_replies(), [], "no run to tell");
}

#[test]
fn a_run_question_is_not_closed_by_the_agents_word() {
    let (mut s, _) = fresh("inbox-chat-run");
    run_asks(&mut s, "run-1", "left or right?");
    let id = questions_of(&s)[0].id.clone();
    assert!(
        s.chat_question(Some(&id)).unwrap().is_none(),
        "the run waits for its own reply"
    );
}

#[test]
fn dismissing_closes_every_waiting_question_and_only_those() {
    let (mut s, _) = fresh("inbox-dismiss");
    for n in 0..300 {
        run_asks(&mut s, &format!("run-{n}"), &format!("question {n}?"));
    }
    let first = questions_of(&s)[0].id.clone();
    s.answer_question(&first, "yes").unwrap();
    let second = questions_of(&s)[1].id.clone();
    s.mark_done(&second).unwrap();
    let mut ids: Vec<String> = questions_of(&s).into_iter().map(|q| q.id).collect();
    let newer = ids.pop().unwrap();
    assert_eq!(s.dismiss_questions(&ids).unwrap(), 297);
    assert!(
        questions_of(&s)[299].waits(),
        "one the operator was not asked about stays"
    );
    assert_eq!(s.dismiss_questions(&[newer]).unwrap(), 1);
    let all = closings(&s);
    assert_eq!(all[0], waits("question 0?"), "the answered one has its answer");
    assert!(
        all[1..].iter().all(|(_, why)| why.as_deref() == Some(CLOSED_DISMISSED)),
        "{all:?}"
    );
    assert_eq!(s.inbox_counts().unwrap().questions, 0);
    assert_eq!(s.dismiss_questions(&ids).unwrap(), 0);
}

/// The operator's case: a session that holds hundreds of old questions, most of them of runs long gone.
#[test]
fn hundreds_of_old_questions_close_in_one_pass() {
    let (mut s, path) = fresh("inbox-hundreds");
    for n in 0..400 {
        run_asks(&mut s, &format!("run-{}", n % 55), &format!("run question {n}?"));
    }
    for n in 0..100 {
        s.record_question(format!("The command guard blocked bash `{n}`"))
            .unwrap();
    }
    agent_asks(&mut s, "toolu_keep", "Still open?");
    let mut s = Session::open(&path).unwrap();
    assert_eq!(s.waiting_question_runs().unwrap().len(), 55);
    let later = questions_of(&s)[400].asked_at + 2 * DAY;
    assert_eq!(s.close_stale_questions(later, &|_| false).unwrap(), 500);
    assert_eq!(s.inbox_counts().unwrap().questions, 1, "the agent's own still waits");
}

/// The questions that wait for the operator now, through every way they close by themselves: the agent's `ask` while
/// its run goes on, the `ask` of a subagent run that still takes a reply, and a command guard's question filed just now.
#[test]
fn a_question_that_waits_is_not_closed_by_the_sweep() {
    let (mut s, _) = fresh("inbox-waits");
    feed(
        &mut s,
        &[
            run_start(),
            user("go", 1),
            assistant("", vec![call("toolu_1", "ask", json!({"question": "Tabs or spaces?"}))]),
            tool_result("toolu_1", "ask", "Question recorded", None, false),
        ],
    );
    run_asks(&mut s, "run-1", "left or right?");
    s.record_question("The command guard blocked bash `x`".to_owned())
        .unwrap();
    let soon = questions_of(&s)[2].asked_at + DAY - 1;
    assert_eq!(s.close_stale_questions(soon, &|_| true).unwrap(), 0);
    assert!(questions_of(&s).iter().all(spidair_session::Question::waits));
    // Days later the agent's own and the running subagent's still wait: age closes only the guard's.
    assert_eq!(s.close_stale_questions(soon + 30 * DAY, &|_| true).unwrap(), 1);
    assert_eq!(
        closings(&s),
        [
            waits("Tabs or spaces?"),
            waits("left or right?"),
            closed("The command guard blocked bash `x`", CLOSED_OLD)
        ]
    );
}

/// An `ask_user_question` dialog that is still open has no result yet: it is no inbox item, so nothing closes or
/// dismisses it, and its answer is recorded when it comes.
#[test]
fn an_open_ask_user_question_is_not_touched() {
    let (mut s, _) = fresh("inbox-dialog-open");
    let args = json!({"questions": [{"question": "Which port?", "header": "Port", "options": [{"label": "80"}]}]});
    feed(
        &mut s,
        &[
            run_start(),
            user("go", 1),
            assistant("", vec![call("toolu_1", "ask_user_question", args)]),
        ],
    );
    assert_eq!(s.close_stale_questions(u64::MAX, &|_| false).unwrap(), 0);
    assert_eq!(questions_of(&s).len(), 0);
    let details =
        json!({"answers": [{"questionIndex": 0, "question": "Which port?", "answer": "80"}], "cancelled": false});
    feed(
        &mut s,
        &[tool_result("toolu_1", "ask_user_question", "80", Some(details), false)],
    );
    let q = &questions_of(&s)[0];
    assert_eq!((q.answer.as_deref(), q.closed.as_deref()), (Some("80"), None));
}

/// The agent says in a run of its own what the operator answered to the question `handle` names.
fn agent_answers(session: &mut Session, handle: &str, answer: &str) {
    let arguments = json!({"text": answer, "thread_or_message_id": handle});
    let mut events = vec![
        run_start(),
        user("the operator says", 2),
        assistant("", vec![call("toolu_answer", "answer", arguments)]),
        tool_result("toolu_answer", "answer", "Recorded", None, false),
    ];
    events.extend(run_end());
    feed(session, &events);
}

/// A run asked, the agent asked the same, and the operator answered in the chat: the run still waits for that answer, so
/// the question does too.
#[test]
fn a_run_question_answered_in_the_chat_waits_until_the_run_has_the_answer() {
    let (mut s, _) = fresh("inbox-chat-also");
    run_asks(&mut s, "run-1", "Which name?");
    agent_asks(&mut s, "toolu_again", "which name");
    let handle = questions_of(&s)[0].handle.clone().unwrap();
    agent_answers(&mut s, &handle, "left");
    assert!(questions_of(&s)[0].waits(), "the run does not have the answer yet");
    let question = questions_of(&s)[0].id.clone();
    let reply = ChatReply {
        question: question.clone(),
        run: "run-1".to_owned(),
        answer: "left".to_owned(),
    };
    assert_eq!(s.take_chat_replies(), [reply]);
    assert_eq!(s.take_chat_replies(), [], "given once");
    s.close_answered_in_chat(&question, "left").unwrap();
    let q = &questions_of(&s)[0];
    assert_eq!(
        (q.closed.as_deref(), q.answer.as_deref()),
        (Some(CLOSED_CHAT), Some("left"))
    );
    assert!(q.done && q.answered_at.is_some());
    // One that was answered or dismissed meanwhile is left as it is.
    s.close_answered_in_chat(&question, "right").unwrap();
    assert_eq!(questions_of(&s)[0].answer.as_deref(), Some("left"));
}

/// The numbers of `ask` questions go on from the highest one the session holds.
#[test]
fn the_last_ask_number_is_the_highest_of_the_session() {
    let (mut s, path) = fresh("inbox-ask-numbers");
    assert_eq!(s.last_ask_number().unwrap(), 0);
    run_asks(&mut s, "run-1", "a run's question has none?");
    for (number, question) in [(2, "two?"), (7, "seven?"), (3, "three?")] {
        let arguments = json!({ "question": question });
        let details = json!({ "handle": ask_handle(number) });
        let mut events = vec![
            run_start(),
            assistant("", vec![call("toolu_ask", "ask", arguments)]),
            tool_result("toolu_ask", "ask", "Question recorded", Some(details), false),
        ];
        events.extend(run_end());
        feed(&mut s, &events);
    }
    assert_eq!(s.last_ask_number().unwrap(), 7);
    assert_eq!(Session::open(&path).unwrap().last_ask_number().unwrap(), 7);
}

/// The run that was blocked died of its provider's error: it did not go on, so the notice waits. One whose request was
/// tried again and answered did go on.
#[test]
fn a_run_that_fails_keeps_its_guard_notices() {
    for retried in [false, true] {
        let (mut s, _) = fresh(if retried {
            "inbox-notice-retried"
        } else {
            "inbox-notice-failed"
        });
        feed(&mut s, &[run_start(), user("go", 1), assistant("trying", vec![])]);
        s.record_question("The command guard blocked bash `x`".to_owned())
            .unwrap();
        let failed = message(Message::Assistant(AssistantMessage {
            timestamp: 1,
            stop_reason: StopReason::Error,
            error_message: Some("overloaded".to_owned()),
            ..Default::default()
        }));
        feed(&mut s, &[failed]);
        if retried {
            feed(&mut s, &[assistant("done another way", vec![])]);
        }
        feed(&mut s, &run_end());
        let q = &questions_of(&s)[0];
        assert_eq!(q.waits(), !retried, "retried: {retried}");
    }
}
