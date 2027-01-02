//! The user's own commands (`!command`): where they run, what the model, the screen and the session get of them, and how they
//! are stopped. The tests that name files or processes in a shell command are for unix.

use std::time::Duration;

#[cfg(unix)]
use spidair_tui::app::ShellUpdate;

use super::*;

/// The commands of the user in the conversation.
fn ran(controls: &Controls) -> Vec<spidair_types::BashExecutionMessage> {
    controls
        .agent
        .messages()
        .into_iter()
        .filter_map(|m| match m {
            Message::BashExecution(b) => Some(b),
            _ => None,
        })
        .collect()
}

/// Waits until the user's command is over.
async fn over(controls: &Controls) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !controls.shell.is_free() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the command did not end");
}

fn shell(command: &str) -> AppCommand {
    AppCommand::Shell {
        command: command.to_owned(),
        hidden: false,
    }
}

#[cfg(unix)]
fn updates(ui: &mut UnboundedReceiver<UiRequest>) -> Vec<ShellUpdate> {
    drain(ui)
        .into_iter()
        .filter_map(|r| match r {
            UiRequest::UserShell(update) => Some(update),
            _ => None,
        })
        .collect()
}

#[cfg(unix)]
#[tokio::test]
async fn a_command_runs_in_the_folder_of_the_run_and_starts_no_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), None);
    assert!(apply(&controls, shell("pwd; exit 4")).await);
    over(&controls).await;
    let here = std::fs::canonicalize(dir.path()).unwrap();
    let [one] = &ran(&controls)[..] else {
        panic!("one command")
    };
    assert_eq!((one.output.as_str(), one.exit_code), (here.to_str().unwrap(), Some(4)));
    assert!(controls.agent.is_idle());
    let shown = updates(&mut ui);
    assert!(
        matches!(shown.first(), Some(ShellUpdate::Started { id, command, hidden: false })
        if *id == one.timestamp && command == "pwd; exit 4")
    );
    assert_eq!(shown.last(), Some(&ShellUpdate::Ended(Box::new(one.clone()))));
}

#[tokio::test]
async fn the_model_is_not_told_of_a_hidden_one() {
    let dir = tempfile::tempdir().unwrap();
    let (controls, _ui, _tx, _commands) = session_controls(dir.path(), None);
    let hidden = AppCommand::Shell {
        command: "echo mine; exit 3".into(),
        hidden: true,
    };
    apply(&controls, hidden).await;
    over(&controls).await;
    let one = &ran(&controls)[0];
    assert_eq!((one.output.as_str(), one.exit_code), ("mine", Some(3)));
    assert_eq!(spidair_types::convert_to_llm(&controls.agent.messages()), []);
}

/// The user's command is not judged (as in the Jobs tab's shell), but a secret in it, in a file it names or in its output
/// reaches neither the model nor the session file nor the screen.
#[cfg(unix)]
#[tokio::test]
async fn secrets_are_hidden_and_the_command_is_not_judged() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let file = elsewhere.path().join(".env");
    let value = ["plain", "word", "of", "mine", "77"].concat();
    std::fs::write(&file, format!("DB_PASSWORD={value}\n")).unwrap();
    let key = ["ghp", "_", "0123456789abcdefghijklmnopqrstuvwxyzAB"].concat();
    let (mut controls, mut ui, _tx, _commands) = session_controls(dir.path(), None);
    controls.guard = Some(spidair::guard::guard_hook(dir.path()));
    let command = format!("cat {}; echo {key}", file.display());
    let judged = serde_json::json!({ "command": command });
    let guard = controls.guard.clone().unwrap();
    assert!(
        ToolHook::before_call(&*guard, "c", "bash", &judged).is_err(),
        "the agent may not run it"
    );
    apply(&controls, shell(&command)).await;
    over(&controls).await;
    let [one] = &ran(&controls)[..] else {
        panic!("one command")
    };
    assert_eq!(one.exit_code, Some(0), "it ran");
    assert!(one.output.contains("DB_PASSWORD=[REDACTED"), "{}", one.output);
    let all = format!("{one:?}{:?}", updates(&mut ui));
    assert!(!all.contains(&value) && !all.contains(&key), "{all}");
}

#[cfg(unix)]
#[tokio::test]
async fn esc_stops_it_and_a_second_one_waits_for_the_first() {
    let dir = tempfile::tempdir().unwrap();
    let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), None);
    apply(&controls, shell("echo begun; sleep 300")).await;
    apply(&controls, shell("echo second")).await;
    let back = drain(&mut ui);
    assert!(
        back.iter()
            .any(|r| matches!(r, UiRequest::ReturnPrompt(line) if line == "!echo second")),
        "it is in the prompt again"
    );
    let printed = async {
        while !matches!(ui.recv().await, Some(UiRequest::UserShell(ShellUpdate::Output { output, .. })) if output.contains("begun"))
        {
        }
    };
    tokio::time::timeout(Duration::from_secs(20), printed).await.unwrap();
    apply(&controls, AppCommand::StopShell).await;
    over(&controls).await;
    let all = ran(&controls);
    assert_eq!(all.len(), 1);
    assert!(all[0].cancelled && all[0].output == "begun", "{all:?}");
}

/// The result belongs to the conversation the command was typed in: every way out of it ends the command first.
#[cfg(unix)]
#[tokio::test]
async fn another_session_ends_the_command_in_its_own() {
    for way in ["new", "resume", "fork", "copy"] {
        let dir = tempfile::tempdir().unwrap();
        let mut here = Session::create(dir.path(), dir.path()).unwrap();
        chat(&mut here, &["before", "ok"]);
        let mut other = Session::create(dir.path(), dir.path()).unwrap();
        chat(&mut other, &["elsewhere", "ok"]);
        let path = other.path().to_owned();
        drop(other);
        let (controls, _ui, _tx, _commands) = session_controls(dir.path(), Some(here));
        let mut events = controls.agent.subscribe();
        apply(&controls, shell("sleep 300")).await;
        match way {
            "new" => controls.new_session().await,
            "resume" => controls.switch_to(&path).await,
            "fork" => {
                let branch = Branch {
                    session: Session::create(dir.path(), dir.path()).unwrap(),
                    editor: None,
                    notice: "Forked.".into(),
                };
                controls.take_branch(branch).await;
            }
            _ => controls.save_copy().await,
        }
        assert!(controls.shell.is_free(), "{way}: it has ended");
        let first = events.try_recv().unwrap();
        assert!(
            matches!(&first, AgentEvent::MessageStart { message } if matches!(&**message, Message::BashExecution(b) if b.cancelled)),
            "{way}: it joined the old conversation first: {first:?}"
        );
        // A copy is the conversation itself; the others are another one.
        assert_eq!(ran(&controls).len(), usize::from(way == "copy"), "{way}");
    }
}

#[tokio::test]
async fn a_command_that_cannot_start_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let gone = dir.path().join("gone");
    let (controls, _ui, _tx, _commands) = session_controls(&gone, None);
    apply(&controls, shell("ls")).await;
    over(&controls).await;
    let one = &ran(&controls)[0];
    assert!(one.output.starts_with("Working directory does not exist"), "{one:?}");
    assert_eq!(one.exit_code, Some(126));
}

/// A command that prints more than the tool keeps: the message says it is cut, and names the file with all of it.
#[cfg(unix)]
#[tokio::test]
async fn a_long_output_is_marked_cut_and_points_at_the_whole_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let (controls, _ui, _tx, _commands) = session_controls(dir.path(), None);
    apply(&controls, shell("seq 1 5000")).await;
    over(&controls).await;
    let [one] = &ran(&controls)[..] else {
        panic!("one command")
    };
    assert!(one.truncated, "{one:?}");
    let path = one.full_output_path.as_deref().expect("the rest is in a file");
    let whole = std::fs::read_to_string(path).expect("the file is there");
    assert!(
        whole.contains("1\n2\n") && whole.contains("5000"),
        "the whole output: {whole:.80}"
    );
    assert_eq!(one.full_output_error, None);
    assert!(
        one.output.contains("5000") && !one.output.contains("\n1\n"),
        "the end is kept: {}",
        one.output
    );
    let _ = std::fs::remove_file(path);
}

/// A panic while the command's output is prepared ends the command cleanly: the shell is free for the next one.
#[cfg(unix)]
#[tokio::test]
async fn a_panic_in_a_command_does_not_leave_the_shell_busy() {
    let dir = tempfile::tempdir().unwrap();
    let (mut controls, _ui, _tx, _commands) = session_controls(dir.path(), None);
    controls.guard = Some(spidair::guard::guard_hook(dir.path()));
    spidair::guard::panic_on_next_redact_run();
    apply(&controls, shell("echo gone")).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while !controls.shell.is_free() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the shell stays busy after a panic");
    assert!(ran(&controls).is_empty(), "the panicked command left a message");
    apply(&controls, shell("echo after")).await;
    over(&controls).await;
    let [one] = &ran(&controls)[..] else {
        panic!("one command ran after the panic")
    };
    assert_eq!(one.output.as_str(), "after");
}
