//! The rows of `/resume` end to end in a pty: the file a row names is the one opened and renamed, and a configured session folder
//! is listed. Unix only (pseudo-terminals).

#![cfg(unix)]

use std::fs;
use std::time::Duration;

use spidair_session::{Session, default_session_dir};
use spidair_testkit::mock_anthropic::Reply;
use spidair_types::{Message, UserMessage};

use crate::interactive_pty::{ENTER, Harness, MODEL, user_texts};
use crate::night_sessions_kill::request_with;
use crate::session_damage_pty::harness_with_session;

/// Two folders hold a session with the same id (a copied or imported file keeps its id): Enter on a row of `/resume`
/// opens the file of that row.
#[test]
fn resume_opens_the_file_of_the_row_when_two_folders_share_a_session_id() {
    let h = Harness::new(vec![Reply::Text("first answer".into())]);
    let mut ids = String::new();
    let mut files = Vec::new();
    for (name, text) in [("alpha", "question of alpha"), ("beta", "question of beta")] {
        let folder = h.cwd.join(name);
        fs::create_dir_all(&folder).unwrap();
        let mut session = Session::create(&default_session_dir(&h.agent, &folder), &folder).unwrap();
        session.append_message(Message::User(UserMessage::new(text))).unwrap();
        if ids.is_empty() {
            session.id().clone_into(&mut ids);
        }
        let own = session.id().to_owned();
        let path = session.path().to_path_buf();
        drop(session);
        let body = fs::read_to_string(&path).unwrap().replace(&own, &ids);
        let renamed = path.with_file_name(path.file_name().unwrap().to_str().unwrap().replace(&own, &ids));
        fs::remove_file(&path).unwrap();
        fs::write(&renamed, body).unwrap();
        files.push(renamed);
    }
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("/resume");
    term.wait_for("this folder");
    term.send(b"\t");
    term.wait_for("question of beta");
    term.send(b"question of alpha");
    term.wait_settled(Duration::from_millis(300));
    term.send(ENTER);
    term.wait_for("Resumed session");
    term.wait_for("question of alpha");
    term.quit();
}

/// Sessions kept in a folder of the operator's choice (`sessionDir`, or this variable) are the ones `/resume` lists.
#[test]
fn resume_lists_the_sessions_of_a_configured_session_folder() {
    let h = Harness::new(vec![Reply::Text("first answer".into())]);
    let dir = h.cwd.join("my-sessions");
    let env = [("SPIDAIR_CODING_AGENT_SESSION_DIR", dir.to_str().unwrap())];
    let mut first = h.spawn_with(&[], &env);
    first.wait_for(MODEL);
    first.type_line("kept elsewhere");
    first.wait_for("first answer");
    first.quit();
    let mut term = h.spawn_with(&[], &env);
    term.wait_for(MODEL);
    term.type_line("/resume");
    term.wait_for("this folder");
    term.wait_settled(Duration::from_millis(400));
    term.wait_for("kept elsewhere");
    term.wait_for("this folder 1");
    term.quit();
}

/// `/fork` of the first prompt puts what the operator typed back in the editor, without the workspace brief.
#[test]
fn forking_the_first_prompt_puts_only_what_was_typed_in_the_editor() {
    let h = Harness::new(vec![Reply::Text("first answer".into())]);
    fs::write(h.cwd.join("notes.md"), "the text of the notes file\n").unwrap();
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("read notes.md please");
    term.wait_for("first answer");
    let sent = user_texts(&request_with(&h, "read notes.md please"));
    assert!(
        sent.iter().any(|t| t.contains("<workspace>")),
        "the prompt has a brief: {sent:?}"
    );
    term.type_line("/fork");
    term.wait_for("Fork from which message?");
    term.send(ENTER);
    term.wait_for("Forked to");
    term.wait_settled(Duration::from_millis(300));
    assert!(!term.screen().contains("workspace>"), "{}", term.screen());
    term.quit();
}

/// Ctrl+R on the row of the session that is open: the running engine knows the new name at once.
#[test]
fn renaming_the_open_session_in_the_panel_names_it_in_the_running_engine() {
    let (h, file) = harness_with_session(&["second answer"]);
    let mut term = h.spawn(&["-c"]);
    term.wait_for("first answer");
    term.type_line("/resume");
    term.wait_for("this folder 1");
    term.send(b"\x12");
    term.wait_for("enter save");
    term.send(b" renamed");
    term.send(ENTER);
    term.wait_for("Renamed the session.");
    term.send(b"\x1b");
    term.wait_until_gone("this folder 1");
    term.type_line("/rename");
    term.wait_for("Session name: first prompt renamed");
    term.type_line("go on");
    term.wait_for("second answer");
    term.quit();
    assert_eq!(
        Session::open(&file).unwrap().user_messages().unwrap().len(),
        2,
        "one branch holds both prompts"
    );
}
