//! The approval dialog through the app: a call that needs approval opens the dialog with its command or diff on screen,
//! and each choice gives the agent the answer it means. The agent side is `Approver::check` through the UI bridge, the
//! way the interactive host wires it.

use std::sync::Arc;
use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Value, json};
use spidair_approve::{Approver, AskBridge, Mode};
use spidair_tui::Theme;
use spidair_tui::app::{App, UiRequest, approval_bridge};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::task::JoinHandle;

/// The approval gate of one session: its approver and the UI bridge it asks through.
struct Gate {
    approver: Arc<Approver>,
    bridge: Arc<dyn AskBridge>,
    ui: UnboundedReceiver<UiRequest>,
}

fn gate(mode: Mode, cwd: &std::path::Path) -> Gate {
    let (tx, ui) = unbounded_channel();
    Gate {
        approver: Arc::new(Approver::new(cwd, mode)),
        bridge: approval_bridge(tx),
        ui,
    }
}

/// A tool call as the agent makes it: the gate's check, on its own task so the test can answer the dialog.
fn call(gate: &Gate, tool: &'static str, args: Value) -> JoinHandle<Result<(), String>> {
    let approver = Arc::clone(&gate.approver);
    let bridge = Arc::clone(&gate.bridge);
    tokio::spawn(async move { approver.check(tool, &args, Some(bridge.as_ref())).await })
}

/// The app with the question the gate asked on its screen (waits for it).
async fn asked(app: &mut App, gate: &mut Gate) {
    let Some(request) = gate.ui.recv().await else {
        panic!("the gate asks the UI");
    };
    app.handle_ui(request, Instant::now());
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), Instant::now());
}

/// Draws `app` on a `width` x `height` test terminal; returns the screen as text, trailing blanks trimmed.
fn screen(app: &mut App, width: u16, height: u16) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

fn shows(app: &mut App, text: &str) -> bool {
    screen(app, 100, 30).iter().any(|row| row.contains(text))
}

fn bash(command: &str) -> Value {
    json!({ "command": command })
}

#[tokio::test]
async fn write_mode_shell_call_opens_the_dialog_with_the_command() {
    let dir = tempfile::tempdir().unwrap();
    let mut gate = gate(Mode::Write, dir.path());
    let pending = call(&gate, "bash", bash("rm old.txt"));
    let mut app = App::new(Theme::default());
    asked(&mut app, &mut gate).await;
    assert!(shows(&mut app, "Allow bash?"), "the dialog's title names the tool");
    assert!(shows(&mut app, "rm old.txt"), "the command is on screen");
    for choice in ["Allow once", "Allow for this session", "Deny"] {
        assert!(shows(&mut app, choice), "{choice} is offered");
    }
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(pending.await.unwrap(), Ok(()));
}

#[tokio::test]
async fn ask_mode_edit_opens_the_dialog_with_the_diff() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/a.rs"), "fn main() {\n    let x = 1;\n}\n").unwrap();
    let mut gate = gate(Mode::Ask, dir.path());
    let args = json!({"path": "src/a.rs", "edits": [{"oldText": "let x = 1;", "newText": "let x = 2;"}]});
    let pending = call(&gate, "edit", args);
    let mut app = App::new(Theme::default());
    asked(&mut app, &mut gate).await;
    assert!(shows(&mut app, "edit `src/a.rs`"), "the path is on screen");
    assert!(shows(&mut app, "-    let x = 1;"), "the removed line is on screen");
    assert!(shows(&mut app, "+    let x = 2;"), "the added line is on screen");
    assert!(
        !shows(&mut app, "Allow for this session"),
        "ask mode offers no session grant"
    );
    press(&mut app, KeyCode::Char('n'));
    assert!(pending.await.unwrap().unwrap_err().contains("Denied by the user"));
}

/// A dialog nobody answers closes at its deadline: the call is refused with the wait it had, and the screen says so.
#[tokio::test(start_paused = true)]
async fn a_dialog_nobody_answers_refuses_with_no_answer_within_the_wait() {
    let dir = tempfile::tempdir().unwrap();
    let mut gate = gate(Mode::Ask, dir.path());
    let pending = call(&gate, "bash", bash("rm a"));
    let mut app = App::new(Theme::default());
    asked(&mut app, &mut gate).await;
    assert!(shows(&mut app, "Allow bash?"), "the dialog is open");
    let refusal = pending.await.unwrap().unwrap_err();
    assert!(refusal.starts_with("no answer within 30 s: bash `rm a`"), "{refusal}");
    assert!(!refusal.contains("Denied by the user"), "{refusal}");
    let expiry = gate.ui.recv().await.expect("the dialog is told to go");
    app.handle_ui(expiry, Instant::now());
    assert!(!shows(&mut app, "Allow bash?"), "the dialog closed");
    assert!(shows(&mut app, "no answer within 30 s"), "the screen says why");
    assert!(!shows(&mut app, "Denied by the user"), "nobody denied it");
}

#[tokio::test]
async fn ask_mode_has_no_session_choice_and_a_does_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut gate = gate(Mode::Ask, dir.path());
    let pending = call(&gate, "bash", bash("rm a"));
    let mut app = App::new(Theme::default());
    asked(&mut app, &mut gate).await;
    assert!(shows(&mut app, "Allow once"));
    assert!(shows(&mut app, "Deny"));
    press(&mut app, KeyCode::Char('a'));
    assert!(shows(&mut app, "Allow once"), "the dialog is still open");
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(pending.await.unwrap(), Ok(()));
}

#[tokio::test]
async fn allow_once_runs_this_call_and_the_next_one_asks_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut gate = gate(Mode::Cached, dir.path());
    let pending = call(&gate, "bash", bash("rm a"));
    let mut app = App::new(Theme::default());
    asked(&mut app, &mut gate).await;
    press(&mut app, KeyCode::Enter);
    assert_eq!(pending.await.unwrap(), Ok(()));
    let next = call(&gate, "bash", bash("rm b"));
    asked(&mut app, &mut gate).await;
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(next.await.unwrap(), Ok(()));
}

#[tokio::test]
async fn deny_refuses_the_call_with_a_message_for_the_model_and_keeps_no_grant() {
    let dir = tempfile::tempdir().unwrap();
    let mut gate = gate(Mode::Cached, dir.path());
    let pending = call(&gate, "bash", bash("rm a"));
    let mut app = App::new(Theme::default());
    asked(&mut app, &mut gate).await;
    press(&mut app, KeyCode::Char('n'));
    let refusal = pending.await.unwrap().unwrap_err();
    assert!(refusal.starts_with("Denied by the user: bash `rm a`"), "{refusal}");
    assert!(refusal.contains("Do not retry it"), "{refusal}");
    let again = call(&gate, "bash", bash("rm a"));
    asked(&mut app, &mut gate).await;
    press(&mut app, KeyCode::Esc);
    assert!(again.await.unwrap().is_err(), "Esc denies too");
}

#[tokio::test]
async fn allow_for_this_session_skips_the_second_prompt_for_the_same_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut gate = gate(Mode::Cached, dir.path());
    let pending = call(&gate, "bash", bash("rm a"));
    let mut app = App::new(Theme::default());
    asked(&mut app, &mut gate).await;
    press(&mut app, KeyCode::Char('a'));
    assert_eq!(pending.await.unwrap(), Ok(()));
    // The same program is granted: no second question reaches the UI.
    let second = gate
        .approver
        .check("bash", &bash("rm b"), Some(gate.bridge.as_ref()))
        .await;
    assert_eq!(second, Ok(()));
    assert!(gate.ui.try_recv().is_err(), "no second dialog");
    // /new clears the grants: the same call asks again.
    gate.approver.clear_grants();
    let third = call(&gate, "bash", bash("rm c"));
    asked(&mut app, &mut gate).await;
    press(&mut app, KeyCode::Char('n'));
    assert!(third.await.unwrap().is_err());
}

#[tokio::test]
async fn a_question_nobody_answers_is_denied() {
    let dir = tempfile::tempdir().unwrap();
    let mut gate = gate(Mode::Write, dir.path());
    let pending = call(&gate, "bash", bash("rm a"));
    // The UI loop is gone: the question cannot be shown, so the call does not run.
    gate.ui.close();
    assert!(pending.await.unwrap().is_err());
}

#[tokio::test]
async fn a_dropped_dialog_denies_the_call() {
    let dir = tempfile::tempdir().unwrap();
    let mut gate = gate(Mode::Write, dir.path());
    let pending = call(&gate, "bash", bash("rm a"));
    let mut app = App::new(Theme::default());
    asked(&mut app, &mut gate).await;
    drop(app);
    assert!(
        pending.await.unwrap().is_err(),
        "a dialog that goes away answers nothing"
    );
}
