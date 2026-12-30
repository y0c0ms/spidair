//! A session brought over from another tool, opened at the start (`--session`): the folder it records is another tool's, so
//! the run does not move there on its own. Print mode has nobody to ask: it stays and says so on stderr. On every system.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::Path;

use serde_json::{Value, json};
use spidair_session::default_session_dir;

use crate::support::Env;
use crate::support::mock::{Reply, turns};

/// The id of the session [`imported_session`] writes.
pub(crate) const IMPORTED: &str = "0199c0de-0000-7000-8000-00000000abcd";

/// A session as an import writes it: it records `folder`, and its answer is marked as another tool's.
pub(crate) fn imported_session(agent: &Path, folder: &Path) {
    let dir = default_session_dir(agent, folder);
    std::fs::create_dir_all(&dir).unwrap();
    let stamp = "2026-11-20T10:00:00.000Z";
    let user = json!({"role": "user", "content": "a question from elsewhere", "timestamp": 1});
    let answer = json!({"role": "assistant", "content": [{"type": "text", "text": "an answer from elsewhere"}],
        "api": "anthropic-messages", "provider": "anthropic", "model": "claude-sonnet-4-5", "stopReason": "stop",
        "usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2}, "timestamp": 2,
        "importedFrom": "claude"});
    let lines = [
        json!({"type": "session", "version": 3, "id": IMPORTED, "timestamp": stamp, "cwd": folder}),
        json!({"type": "message", "id": "m1", "parentId": null, "timestamp": stamp, "message": user}),
        json!({"type": "message", "id": "m2", "parentId": "m1", "timestamp": stamp, "message": answer}),
    ];
    let text = format!("{}\n", lines.map(|line| line.to_string()).join("\n"));
    std::fs::write(dir.join(format!("2026-11-20T10-00-00-000Z_{IMPORTED}.jsonl")), text).unwrap();
}

fn write_a_file(body: &Value) -> Reply {
    if turns(body) < 2 {
        return Reply::ToolUse {
            name: "write".into(),
            input: json!({"path": "made.txt", "content": "made"}),
        };
    }
    Reply::Text("The file is made.".into())
}

/// Runs a prompt on an imported session that records `folder` (a folder of the test world) and returns its stderr. The file
/// the model writes by a relative path shows where the run worked.
async fn stays_here(folder: impl Fn(&Env) -> std::path::PathBuf) -> String {
    let env = Env::new(write_a_file, &json!({})).await;
    let folder = folder(&env);
    std::fs::create_dir_all(&folder).unwrap();
    imported_session(&env.agent_dir, &folder);
    let home = env.home.display().to_string();
    let vars = [("SPIDAIR_PROFILE", "interactive"), ("USERPROFILE", home.as_str())];
    let fin = env.spidair_with(&["-p", "--session", IMPORTED, "make a file"], &vars);
    assert!(fin.success, "{}", fin.stderr);
    assert!(
        !folder.join("made.txt").exists(),
        "nothing is made in the recorded folder"
    );
    assert!(env.repo.join("made.txt").exists(), "the run works where it was started");
    assert!(
        fin.stderr.contains(&folder.display().to_string()),
        "it says so: {}",
        fin.stderr
    );
    fin.stderr
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_print_run_on_an_imported_session_stays_in_its_folder_and_says_so() {
    let said = stays_here(|env| env.root.path().join("elsewhere")).await;
    assert!(said.contains("The run stays in this folder"), "{said}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_never_moves_into_the_home_folder_for_an_imported_session() {
    let said = stays_here(|env| env.home.clone()).await;
    assert!(said.contains("the home directory"), "{said}");
}
