//! The agent's own files and the operator's answer on screen: a change to `models.json` asks in every mode, and a
//! session grant or a write elsewhere does not change that; `confirm` asks a host-built question in every mode.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use spidair_approve::{Answer, Approver, AskBridge, AskRequest, Decision, Mode};
use spidair_types::BoxFuture;

const AGENT: &str = "/home/u/.config/spidair/agent";

/// Answers every question with `answer` and counts the questions.
struct Fake {
    answer: Answer,
    asked: AtomicUsize,
}

impl Fake {
    fn new(answer: Answer) -> Arc<Self> {
        Arc::new(Self {
            answer,
            asked: AtomicUsize::new(0),
        })
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

impl AskBridge for Fake {
    fn ask(&self, _req: AskRequest) -> BoxFuture<'_, Answer> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let answer = self.answer;
        Box::pin(async move { answer })
    }
}

/// An approver for a session in `/w` whose agent dir is [`AGENT`], with `/home/u` as home.
fn session(mode: Mode) -> Approver {
    Approver::new("/w", mode).with_agent_dir(AGENT, Some("/home/u".into()))
}

fn edit_models() -> (&'static str, Value) {
    (
        "edit",
        json!({"path": "/home/u/.config/spidair/agent/models.json", "edits": []}),
    )
}

#[tokio::test]
async fn an_edit_of_the_models_file_asks_in_every_mode() {
    for mode in Mode::ALL {
        let app = session(mode);
        let fake = Fake::new(Answer::AllowOnce);
        let (tool, args) = edit_models();
        assert!(app.check(tool, &args, Some(fake.as_ref())).await.is_ok(), "{mode}");
        assert_eq!(fake.asked(), 1, "{mode}: the operator is asked");
    }
}

#[tokio::test]
async fn the_question_names_the_rule_and_offers_once_or_deny_only() {
    let app = session(Mode::Yolo);
    let question = Fake::new(Answer::AllowSession);
    let (tool, args) = edit_models();
    app.check(tool, &args, Some(question.as_ref())).await.expect("allowed");
    let Decision::Ask(req) = app.decide(tool, &args) else {
        panic!("a config change asks");
    };
    assert!(req.summary.contains("config.models-write"), "{}", req.summary);
    assert!(!req.offers_session, "a config change is allowed by one answer only");
}

#[tokio::test]
async fn an_allow_for_the_session_does_not_remember_a_config_change() {
    let app = session(Mode::Write);
    let fake = Fake::new(Answer::AllowSession);
    let (tool, args) = edit_models();
    assert!(app.check(tool, &args, Some(fake.as_ref())).await.is_ok());
    assert!(app.check(tool, &args, Some(fake.as_ref())).await.is_ok());
    assert_eq!(fake.asked(), 2, "the second change asks again");
}

#[tokio::test]
async fn a_session_grant_of_the_agent_dir_does_not_cover_its_models_file() {
    // In cached mode an edit in the agent dir (say, a notes file) was granted for the session: that grant is a key of
    // the directory, and it must not run a change to models.json without asking.
    let app = session(Mode::Cached);
    app.restore_grants(&[("edit".to_owned(), AGENT.to_owned())]);
    let fake = Fake::new(Answer::Deny);
    let (tool, args) = edit_models();
    let refused = app.check(tool, &args, Some(fake.as_ref())).await.expect_err("denied");
    assert!(refused.starts_with("Denied by the user:"), "{refused}");
    assert_eq!(fake.asked(), 1);
}

#[tokio::test]
async fn a_deny_refuses_the_change_and_the_next_one_asks_again() {
    let app = session(Mode::Yolo);
    let fake = Fake::new(Answer::Deny);
    let (tool, args) = edit_models();
    let refused = app.check(tool, &args, Some(fake.as_ref())).await.expect_err("denied");
    assert!(refused.contains("config.models-write"), "{refused}");
    assert!(
        refused.ends_with("Do not retry it; ask the user how to proceed."),
        "{refused}"
    );
    assert!(app.check(tool, &args, Some(fake.as_ref())).await.is_err());
    assert_eq!(fake.asked(), 2);
}

#[tokio::test]
async fn with_nobody_to_ask_a_config_change_is_refused_in_every_mode() {
    for mode in Mode::ALL {
        let app = session(mode);
        let (tool, args) = edit_models();
        let refused = app.check(tool, &args, None).await.expect_err("refused");
        assert!(refused.starts_with("Blocked: edit `"), "{mode}: {refused}");
        assert!(refused.contains("config.models-write"), "{mode}: {refused}");
        assert!(
            refused.ends_with("Nobody can answer here: ask the operator to make this change."),
            "{mode}: {refused}"
        );
    }
}

#[tokio::test]
async fn a_shell_write_of_the_models_file_asks_and_a_read_does_not() {
    let app = session(Mode::Yolo);
    let fake = Fake::new(Answer::AllowOnce);
    let write = json!({"command": "jq '.m.subagent = true' ~/.config/spidair/agent/models.json > /tmp/m && cp /tmp/m ~/.config/spidair/agent/models.json"});
    assert!(app.check("bash", &write, Some(fake.as_ref())).await.is_ok());
    assert_eq!(fake.asked(), 1, "the write asks in yolo");
    let read = json!({"command": "cat ~/.config/spidair/agent/models.json"});
    assert!(app.check("bash", &read, Some(fake.as_ref())).await.is_ok());
    assert_eq!(fake.asked(), 1, "a read of it runs");
}

/// What a host asks before it takes an earlier answer for a call: these take one of their own.
#[test]
fn a_change_of_an_agent_file_is_told_from_another_write() {
    let app = session(Mode::Yolo);
    let (tool, args) = edit_models();
    assert!(app.changes_agent_file(tool, &args));
    assert!(app.changes_agent_file("bash", &json!({"command": "rm ~/.config/spidair/agent/models.json"})));
    assert!(!app.changes_agent_file("bash", &json!({"command": "rm notes.txt"})));
    assert!(!app.changes_agent_file("edit", &json!({"path": "src/main.rs", "edits": []})));
}

/// A write to a file that is not the agent's own: no config question, so the mode decides as it always did.
#[tokio::test]
async fn a_write_elsewhere_does_not_ask_the_config_question() {
    for command in ["echo x > notes.txt", "sed -i s/a/b/ src/settings.json"] {
        let app = session(Mode::Write);
        let fake = Fake::new(Answer::Deny);
        assert!(
            app.check("bash", &json!({"command": command}), Some(fake.as_ref()))
                .await
                .is_err()
        );
        assert_eq!(
            fake.asked(),
            1,
            "{command}: write mode asks a mutating shell call as before"
        );
        let app = session(Mode::Yolo);
        let fake = Fake::new(Answer::Deny);
        assert!(
            app.check("bash", &json!({"command": command}), Some(fake.as_ref()))
                .await
                .is_ok()
        );
        assert_eq!(fake.asked(), 0, "{command}: yolo does not ask");
    }
    let app = session(Mode::Write);
    let fake = Fake::new(Answer::Deny);
    let edit = json!({"path": "src/models.json", "edits": []});
    assert!(app.check("edit", &edit, Some(fake.as_ref())).await.is_ok());
    assert_eq!(fake.asked(), 0, "an edit of a repo's own file runs in write mode");
}

#[test]
fn without_an_agent_dir_the_models_file_is_an_ordinary_edit() {
    let app = Approver::new("/w", Mode::Write);
    let (tool, args) = edit_models();
    assert_eq!(app.decide(tool, &args), Decision::Allow);
}

#[tokio::test]
async fn confirm_once_asks_again_on_the_next_question() {
    let app = Approver::new("/w", Mode::Ask);
    let fake = Fake::new(Answer::AllowOnce);
    let req = model_question("a/tiny", true);
    assert!(app.confirm(req.clone(), fake.as_ref()).await.is_ok());
    assert!(app.confirm(req, fake.as_ref()).await.is_ok());
    assert_eq!(fake.asked(), 2);
}

#[tokio::test]
async fn confirm_session_runs_the_same_question_without_asking_until_the_session_clears() {
    let app = Approver::new("/w", Mode::Ask);
    let fake = Fake::new(Answer::AllowSession);
    assert!(app.confirm(model_question("a/tiny", true), fake.as_ref()).await.is_ok());
    assert!(app.confirm(model_question("a/tiny", true), fake.as_ref()).await.is_ok());
    assert_eq!(fake.asked(), 1, "the session allow holds for the same model");
    assert!(
        app.confirm(model_question("b/other", true), fake.as_ref())
            .await
            .is_ok()
    );
    assert_eq!(fake.asked(), 2, "another model asks");
    app.clear_grants();
    assert!(app.confirm(model_question("a/tiny", true), fake.as_ref()).await.is_ok());
    assert_eq!(fake.asked(), 3, "a new session asks again");
}

#[tokio::test]
async fn confirm_stores_a_session_allow_only_where_it_is_offered() {
    let app = Approver::new("/w", Mode::Ask);
    let fake = Fake::new(Answer::AllowSession);
    assert!(
        app.confirm(model_question("a/tiny", false), fake.as_ref())
            .await
            .is_ok()
    );
    assert!(
        app.confirm(model_question("a/tiny", false), fake.as_ref())
            .await
            .is_ok()
    );
    assert_eq!(fake.asked(), 2);
}

#[tokio::test]
async fn confirm_deny_refuses_with_the_summary_and_is_not_remembered() {
    let app = Approver::new("/w", Mode::Yolo);
    let fake = Fake::new(Answer::Deny);
    let refused = app
        .confirm(model_question("a/tiny", true), fake.as_ref())
        .await
        .expect_err("denied");
    assert_eq!(
        refused,
        "Denied by the user: a subagent on model a/tiny. Do not retry it; ask the user how to proceed."
    );
    assert!(
        app.confirm(model_question("a/tiny", true), fake.as_ref())
            .await
            .is_err()
    );
    assert_eq!(fake.asked(), 2, "a refusal is not a grant: the next question asks");
}

fn model_question(model: &str, offers_session: bool) -> AskRequest {
    AskRequest {
        tool: "subagent".to_owned(),
        pattern: format!("model {model}"),
        summary: format!("a subagent on model {model}"),
        detail: String::new(),
        offers_session,
        deny_focused: false,
        rule: None,
    }
}

/// Keeps the question it was asked and refuses it.
#[derive(Default)]
struct Seen(std::sync::Mutex<Vec<AskRequest>>);

impl AskBridge for Seen {
    fn ask(&self, req: AskRequest) -> BoxFuture<'_, Answer> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(req);
        Box::pin(async { Answer::Deny })
    }
}

/// The dialog draws the detail, not the summary: the reason has to be in it, and Enter alone must not allow it.
#[tokio::test]
async fn the_question_of_a_config_change_says_why_and_starts_on_deny() {
    let app = session(Mode::Yolo);
    let seen = Seen::default();
    let (tool, args) = edit_models();
    app.check(tool, &args, Some(&seen)).await.expect_err("denied");
    // A plain question, for comparison.
    let plain = session(Mode::Ask);
    plain
        .check("bash", &json!({"command": "rm x"}), Some(&seen))
        .await
        .expect_err("denied");
    let asked = seen.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let why = asked[0].detail.lines().next().unwrap_or_default();
    assert!(why.contains("(config.models-write)"), "{why}");
    assert!(
        asked[0].detail.lines().count() > 1,
        "the change is shown under the reason"
    );
    assert!(asked[0].deny_focused);
    assert_eq!(asked[1].detail, "rm x");
    assert!(!asked[1].deny_focused);
}

/// Away mode: nobody can answer, so nothing waits for an answer.
#[tokio::test]
async fn while_away_a_call_that_would_ask_is_refused_without_a_question() {
    let app = session(Mode::Cached);
    app.restore_grants(&[("bash".to_owned(), "cargo".to_owned())]);
    app.away_latch().store(true, Ordering::SeqCst);
    let fake = Fake::new(Answer::AllowOnce);
    let rm = json!({"command": "rm x"});
    for bridge in [Some(fake.as_ref() as &dyn AskBridge), None] {
        let refused = app.check("bash", &rm, bridge).await.expect_err("refused");
        assert!(
            refused.starts_with("Away mode is on and nobody can answer: bash `rm x`"),
            "{refused}"
        );
    }
    let (tool, args) = edit_models();
    app.check(tool, &args, Some(fake.as_ref()))
        .await
        .expect_err("a config change too");
    let mut question = AskRequest {
        tool: "subagent".into(),
        pattern: "m".into(),
        summary: "a subagent on m".into(),
        detail: String::new(),
        offers_session: true,
        deny_focused: false,
        rule: None,
    };
    let refused = app.confirm(question.clone(), fake.as_ref()).await.expect_err("refused");
    assert!(refused.contains("a subagent on m"), "{refused}");
    assert_eq!(fake.asked(), 0, "no question was put");
    // What was granted or needs no leave runs as before.
    app.check("bash", &json!({"command": "cargo test"}), Some(fake.as_ref()))
        .await
        .expect("granted");
    app.check("bash", &json!({"command": "ls"}), Some(fake.as_ref()))
        .await
        .expect("reads only");
    app.restore_grants(&[("subagent".to_owned(), "m".to_owned())]);
    question.offers_session = true;
    app.confirm(question, fake.as_ref()).await.expect("granted");
}

/// `~` in a question's path is the home folder the session was given.
#[tokio::test]
async fn a_question_reads_the_file_in_the_session_home() {
    let home = std::env::temp_dir().join(format!("spidair-approve-home-{}", std::process::id()));
    std::fs::create_dir_all(&home).expect("home");
    std::fs::write(home.join("rc"), "keep\n").expect("rc");
    let app = Approver::new("/w", Mode::Ask).with_agent_dir(AGENT, Some(home.clone()));
    let seen = Seen::default();
    let write = json!({"path": "~/rc", "content": "new\n"});
    app.check("write", &write, Some(&seen)).await.expect_err("denied");
    let detail = seen.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)[0]
        .detail
        .clone();
    std::fs::remove_dir_all(&home).ok();
    assert!(detail.contains("\n-keep\n+new"), "{detail}");
}
