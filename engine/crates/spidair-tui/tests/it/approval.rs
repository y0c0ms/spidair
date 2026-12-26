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
    for choice in ["Allow once", "Allow every `rm` command for this session", "Deny"] {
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

/// A question that opens while the user is typing does not take the words as its answer: the `y` of `my` allowed the
/// command. The letters go on into the prompt and Enter does nothing until the typing pauses; then the keys answer.
#[tokio::test]
async fn letters_typed_as_the_question_opens_do_not_answer_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut gate = gate(Mode::Ask, dir.path());
    let mut app = App::new(Theme::default());
    let start = Instant::now();
    let at = |ms: u64| start + std::time::Duration::from_millis(ms);
    let key = |app: &mut App, code, now| {
        app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), now);
    };
    for (i, c) in (0u64..).zip("keep m".chars()) {
        key(&mut app, KeyCode::Char(c), at(100 * i));
    }
    let pending = call(&gate, "bash", bash("rm a"));
    asked(&mut app, &mut gate).await;
    let typed = [
        KeyCode::Char('y'),
        KeyCode::Char('n'),
        KeyCode::Backspace,
        KeyCode::Enter,
    ];
    for (i, code) in (0u64..).zip(typed) {
        key(&mut app, code, at(600 + 100 * i));
    }
    assert!(shows(&mut app, "Allow bash?"), "the question waits for an answer");
    assert_eq!(app.editor_mut().text(), "keep my", "the words are in the prompt");
    key(&mut app, KeyCode::Char('n'), at(2_500));
    assert!(!shows(&mut app, "Allow bash?"), "after a pause the key is the answer");
    assert!(pending.await.unwrap().unwrap_err().contains("Denied by the user"));
    assert_eq!(app.editor_mut().text(), "keep my");
}

/// Esc is the question's at once, and so is a letter when the prompt's text was sent before the question came.
#[tokio::test]
async fn esc_and_the_keys_after_a_sent_prompt_answer_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut gate = gate(Mode::Ask, dir.path());
    let mut app = App::new(Theme::default());
    press(&mut app, KeyCode::Char('x'));
    let pending = call(&gate, "bash", bash("rm a"));
    asked(&mut app, &mut gate).await;
    press(&mut app, KeyCode::Esc);
    assert!(pending.await.unwrap().unwrap_err().contains("Denied by the user"));

    press(&mut app, KeyCode::Enter);
    let pending = call(&gate, "bash", bash("rm b"));
    asked(&mut app, &mut gate).await;
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(pending.await.unwrap(), Ok(()));
}

/// While the typed keys go to the prompt the question says so in place of its keys, on a wide and a narrow screen. Enter does
/// not make the wait longer, and at its end the app wakes up, draws the keys again and the next Enter answers.
#[tokio::test]
async fn the_question_says_that_the_keys_go_to_the_prompt_and_enter_does_not_renew_the_wait() {
    const HELD: &str = "Still typing: the keys go to your prompt. Pause a second to answer.";
    let dir = tempfile::tempdir().unwrap();
    let mut gate = gate(Mode::Ask, dir.path());
    let mut app = App::new(Theme::default());
    let start = Instant::now();
    let at = |ms: u64| start + std::time::Duration::from_millis(ms);
    let key = |app: &mut App, code, now| {
        app.fix_draw_clock(Some(now));
        app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), now);
    };
    key(&mut app, KeyCode::Char('x'), at(0));
    let pending = call(&gate, "bash", bash("rm a"));
    asked(&mut app, &mut gate).await;
    assert!(shows(&mut app, HELD) && !shows(&mut app, "esc deny"));
    let narrow = screen(&mut app, 40, 30).join("\n");
    assert!(narrow.contains("Typing to prompt; pause 1 s to answer"), "{narrow}");
    for ms in [300, 600, 900] {
        key(&mut app, KeyCode::Enter, at(ms));
    }
    assert!(shows(&mut app, HELD), "the question still waits");
    assert_eq!(
        app.next_deadline(at(900)),
        Some(at(1_000)),
        "the app wakes when the wait ends"
    );
    screen(&mut app, 100, 30);
    app.fix_draw_clock(Some(at(1_000)));
    app.tick(at(1_000));
    assert!(app.needs_draw(), "the question is drawn again");
    assert!(!shows(&mut app, HELD) && shows(&mut app, "esc deny"));
    key(&mut app, KeyCode::Enter, at(1_100));
    assert_eq!(
        pending.await.unwrap(),
        Ok(()),
        "a second after the last letter Enter answers"
    );
    assert_eq!(app.editor_mut().text(), "x");
}

/// A tool's yes/no question (the MCP sign-in, "Yes" first) is guarded as an approval is: an Enter or a `y` meant for the
/// prompt does not accept it.
#[test]
fn letters_typed_as_a_tools_yes_no_question_opens_do_not_accept_it() {
    let mut app = App::new(Theme::default());
    let start = Instant::now();
    let at = |ms: u64| start + std::time::Duration::from_millis(ms);
    let key = |app: &mut App, code, now| {
        app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), now);
    };
    key(&mut app, KeyCode::Char('m'), at(0));
    let (reply, mut answer) = tokio::sync::oneshot::channel();
    app.handle_ui(
        UiRequest::Confirm {
            title: "Sign in to MCP server web?".into(),
            message: "Your browser will open the sign-in page.".into(),
            reply,
        },
        at(100),
    );
    key(&mut app, KeyCode::Char('y'), at(200));
    key(&mut app, KeyCode::Enter, at(300));
    assert!(answer.try_recv().is_err(), "not answered");
    assert_eq!(app.editor_mut().text(), "my");
    key(&mut app, KeyCode::Char('n'), at(1_300));
    assert_eq!(answer.try_recv(), Ok(false));
}

/// Alt+Enter sends the prompt's text (as a follow-up) as Enter does: a question right after it takes the keys at once.
#[tokio::test]
async fn a_queued_follow_up_ends_the_typing() {
    let dir = tempfile::tempdir().unwrap();
    let mut gate = gate(Mode::Ask, dir.path());
    let mut app = App::new(Theme::default());
    app.handle_agent(&spidair_types::AgentEvent::AgentStart, Instant::now());
    press(&mut app, KeyCode::Char('x'));
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)),
        Instant::now(),
    );
    assert_eq!(app.editor_mut().text(), "", "the text was queued");
    let pending = call(&gate, "bash", bash("rm a"));
    asked(&mut app, &mut gate).await;
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(pending.await.unwrap(), Ok(()));
}

/// A command taken from the command list ends the typing too: the question it opens (`/rewind`'s overwrite) takes the next
/// key, however fast it comes.
#[test]
fn a_question_after_a_command_from_the_list_answers_at_once() {
    let mut app = App::new(Theme::default());
    for c in "/ne".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.editor_mut().text(), "", "the command ran");
    let (reply, mut answer) = tokio::sync::oneshot::channel();
    app.handle_ui(
        UiRequest::ConfirmDefaultNo {
            title: "Overwrite 1 files changed outside the agent?".into(),
            message: "a.txt".into(),
            reply,
        },
        Instant::now(),
    );
    press(&mut app, KeyCode::Enter);
    assert_eq!(answer.try_recv(), Ok(false));
}
