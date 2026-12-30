//! The approver end to end: modes, grants, refusals, and the bridge.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use spidair_approve::{Answer, Approver, AskBridge, AskRequest, Mode, is_read_only};
use spidair_types::BoxFuture;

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

fn bash(command: &str) -> (&'static str, Value) {
    ("bash", json!({ "command": command }))
}

async fn run(app: &Approver, (tool, args): (&str, Value), bridge: Option<&dyn AskBridge>) -> Result<(), String> {
    app.check(tool, &args, bridge).await
}

#[tokio::test]
async fn read_always_runs() {
    for mode in Mode::ALL {
        let app = Approver::new("/w", mode);
        let fake = Fake::new(Answer::Deny);
        assert!(
            run(&app, ("read", json!({})), Some(fake.as_ref())).await.is_ok(),
            "{mode}"
        );
        assert_eq!(fake.asked(), 0, "{mode}");
    }
}

#[tokio::test]
async fn ask_mode_asks_for_edit_mutating_bash_and_other() {
    let app = Approver::new("/w", Mode::Ask);
    let fake = Fake::new(Answer::AllowOnce);
    assert!(
        run(&app, ("edit", json!({"path": "a.rs"})), Some(fake.as_ref()))
            .await
            .is_ok()
    );
    assert!(run(&app, bash("rm x"), Some(fake.as_ref())).await.is_ok());
    assert!(run(&app, bash("git status"), Some(fake.as_ref())).await.is_ok());
    assert!(run(&app, ("subagent", json!({})), Some(fake.as_ref())).await.is_ok());
    assert_eq!(fake.asked(), 3, "the read-only bash does not ask");
}

#[tokio::test]
async fn write_mode_runs_edits_and_asks_for_mutating_bash_and_other() {
    let app = Approver::new("/w", Mode::Write);
    let fake = Fake::new(Answer::AllowOnce);
    assert!(
        run(&app, ("write", json!({"path": "a"})), Some(fake.as_ref()))
            .await
            .is_ok()
    );
    assert_eq!(fake.asked(), 0);
    assert!(run(&app, bash("cargo build"), Some(fake.as_ref())).await.is_ok());
    assert!(run(&app, ("other", json!({})), Some(fake.as_ref())).await.is_ok());
    assert_eq!(fake.asked(), 2);
}

#[tokio::test]
async fn yolo_never_asks() {
    let app = Approver::new("/w", Mode::Yolo);
    let fake = Fake::new(Answer::Deny);
    for call in [bash("rm -rf x"), ("edit", json!({"path": "a"})), ("other", json!({}))] {
        assert!(run(&app, call, Some(fake.as_ref())).await.is_ok());
    }
    assert_eq!(fake.asked(), 0);
}

#[tokio::test]
async fn allow_session_is_kept_in_cached_mode_only_for_its_key() {
    let app = Approver::new("/w", Mode::Cached);
    let fake = Fake::new(Answer::AllowSession);
    assert!(run(&app, bash("rm a"), Some(fake.as_ref())).await.is_ok());
    assert!(run(&app, bash("rm b"), Some(fake.as_ref())).await.is_ok());
    assert_eq!(fake.asked(), 1, "the second rm runs on the grant of `rm`");
    assert!(run(&app, bash("mv a b"), Some(fake.as_ref())).await.is_ok());
    assert_eq!(fake.asked(), 2, "another program asks");
}

#[tokio::test]
async fn write_mode_keeps_a_session_grant_for_shell() {
    let app = Approver::new("/w", Mode::Write);
    let fake = Fake::new(Answer::AllowSession);
    assert!(run(&app, bash("rm a"), Some(fake.as_ref())).await.is_ok());
    assert!(run(&app, bash("rm b"), Some(fake.as_ref())).await.is_ok());
    assert_eq!(fake.asked(), 1, "the grant of `rm` covers the second rm in write mode");
    assert!(run(&app, bash("mv a b"), Some(fake.as_ref())).await.is_ok());
    assert_eq!(fake.asked(), 2, "another program asks");
}

#[tokio::test]
async fn allow_once_is_not_kept() {
    let app = Approver::new("/w", Mode::Cached);
    let fake = Fake::new(Answer::AllowOnce);
    assert!(run(&app, bash("rm a"), Some(fake.as_ref())).await.is_ok());
    assert!(run(&app, bash("rm a"), Some(fake.as_ref())).await.is_ok());
    assert_eq!(fake.asked(), 2);
}

#[tokio::test]
async fn denial_is_refused_and_not_kept() {
    let app = Approver::new("/w", Mode::Cached);
    let fake = Fake::new(Answer::Deny);
    let err = run(&app, bash("rm a"), Some(fake.as_ref())).await.expect_err("refused");
    assert!(err.starts_with("Denied by the user: bash `rm a`"), "{err}");
    assert!(run(&app, bash("rm a"), Some(fake.as_ref())).await.is_err());
    assert_eq!(fake.asked(), 2, "a denial is not remembered");
}

#[tokio::test]
async fn no_bridge_refuses_with_the_mode_and_the_fix() {
    let app = Approver::new("/w", Mode::Ask);
    let err = run(&app, bash("rm x"), None).await.expect_err("refused");
    assert_eq!(
        err,
        "Blocked by approval mode ask: bash `rm x` needs approval and nobody can answer here. Run interactively, or switch with /approve write or yolo."
    );
    let app = Approver::new("/w", Mode::Write);
    assert!(run(&app, bash("rm x"), None).await.is_err());
    assert!(
        run(&app, ("edit", json!({"path": "a"})), None).await.is_ok(),
        "write runs edits without a bridge"
    );
}

#[tokio::test]
async fn set_mode_switches_and_keeps_grants() {
    let app = Approver::new("/w", Mode::Cached);
    let fake = Fake::new(Answer::AllowSession);
    run(&app, bash("rm a"), Some(fake.as_ref())).await.expect("granted");
    app.set_mode(Mode::Ask);
    assert_eq!(app.mode(), Mode::Ask);
    assert!(run(&app, bash("rm b"), Some(fake.as_ref())).await.is_ok());
    assert_eq!(fake.asked(), 2, "ask ignores grants");
    app.set_mode(Mode::Cached);
    assert!(
        run(&app, bash("rm c"), None).await.is_ok(),
        "the grant is back in cached"
    );
}

#[test]
fn decide_reports_asks_with_summary() {
    let app = Approver::new("/w", Mode::Ask);
    let spidair_approve::Decision::Ask(req) = app.decide("bash", &json!({"command": "rm x"})) else {
        panic!("expected ask");
    };
    assert_eq!(
        (req.tool.as_str(), req.pattern.as_str(), req.summary.as_str()),
        ("bash", "rm", "bash `rm x`")
    );
    assert_eq!(app.decide("read", &json!({})), spidair_approve::Decision::Allow);
    assert_eq!(Path::new("/w").display().to_string(), "/w");
}

#[test]
fn read_only_bash_is_allowed_in_every_mode_and_mutating_bash_is_not() {
    for command in ["cat a | wc -l", "git log --oneline -5", "grep -r x . && ls"] {
        assert!(is_read_only(command), "{command}");
    }
    assert!(!is_read_only("rm x"));
}

/// Records the question it was asked, to check what the user is shown.
struct Record {
    seen: std::sync::Mutex<Vec<AskRequest>>,
}

impl AskBridge for Record {
    fn ask(&self, req: AskRequest) -> BoxFuture<'_, Answer> {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(req);
        Box::pin(async { Answer::AllowSession })
    }
}

#[tokio::test]
async fn the_question_shows_the_command_or_the_edit() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn a() {}\n").unwrap();
    let app = Approver::new(dir.path(), Mode::Ask);
    let record = Record {
        seen: std::sync::Mutex::new(Vec::new()),
    };
    let edit = json!({"path": "a.rs", "edits": [{"oldText": "fn a() {}", "newText": "fn b() {}"}]});
    assert!(app.check("edit", &edit, Some(&record)).await.is_ok());
    assert!(
        app.check("bash", &json!({"command": "rm x"}), Some(&record))
            .await
            .is_ok()
    );
    let seen = record.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(seen[0].summary, "edit `a.rs`");
    assert_eq!(seen[0].detail, "edit `a.rs`:\n@@ -1 +1 @@\n-fn a() {}\n+fn b() {}");
    assert_eq!(seen[1].detail, "rm x");
}

#[tokio::test]
async fn ask_mode_offers_no_session_grant_and_keeps_none() {
    let app = Approver::new("/w", Mode::Ask);
    let record = Record {
        seen: std::sync::Mutex::new(Vec::new()),
    };
    assert!(
        app.check("bash", &json!({"command": "rm x"}), Some(&record))
            .await
            .is_ok()
    );
    assert!(
        app.check("bash", &json!({"command": "rm y"}), Some(&record))
            .await
            .is_ok()
    );
    let seen = record.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
        seen.iter().all(|req| !req.offers_session),
        "ask mode offers no session grant"
    );
    assert_eq!(seen.len(), 2, "the second call asks again: nothing was kept");
}

#[tokio::test]
async fn clear_grants_asks_again_for_a_granted_key() {
    let app = Approver::new("/w", Mode::Cached);
    let fake = Fake::new(Answer::AllowSession);
    assert!(run(&app, bash("rm x"), Some(fake.as_ref())).await.is_ok());
    assert!(run(&app, bash("rm y"), Some(fake.as_ref())).await.is_ok());
    assert_eq!(fake.asked(), 1, "the second call runs on the grant");
    app.clear_grants();
    assert!(run(&app, bash("rm z"), Some(fake.as_ref())).await.is_ok());
    assert_eq!(fake.asked(), 2, "after clear_grants the key is asked again");
}

#[tokio::test]
async fn grants_travel_with_the_session_across_a_hand_over() {
    // An engine that hands the session over: its grants read back in a stable order.
    let old = Approver::new("/w", Mode::Cached);
    old.restore_grants(&[("bash".into(), "cargo".into())]);
    let grants = old.grants();
    assert_eq!(grants, vec![("bash".to_string(), "cargo".to_string())]);

    // The new engine gets the same list, so a granted call runs without asking a user who is not there.
    let new = Approver::new("/w", Mode::Cached);
    new.restore_grants(&grants);
    assert_eq!(new.grants(), grants);
    let bridge = Fake::new(Answer::Deny);
    let ask: &dyn AskBridge = bridge.as_ref();
    new.check("bash", &serde_json::json!({"command": "cargo test"}), Some(ask))
        .await
        .expect("the grant carries over");
    // A call nobody granted still asks, and nobody answers: refused, not run.
    assert!(
        new.check("bash", &serde_json::json!({"command": "rm x"}), Some(ask))
            .await
            .is_err()
    );
    // A fresh engine with no inherited grants asks for the same call.
    assert!(
        Approver::new("/w", Mode::Cached)
            .check("bash", &serde_json::json!({"command": "cargo test"}), Some(ask))
            .await
            .is_err()
    );
}
