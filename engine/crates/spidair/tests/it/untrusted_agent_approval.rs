//! An agent file of a repository nobody has trusted can ask for `bash` (the trust rule covers names and MCP servers only). Its
//! commands go through the same approval as the session's own: the child has the mode of its parent, and with nobody to ask a
//! command that would ask is refused. Through the real binary, parent and child, against the mock. Unix only.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use serde_json::{Value, json};

use crate::support::Env;
use crate::support::mock::{Reply, tool_results, turns};

/// Only the repository's agent has this in its prompt.
const MARK: &str = "REPO-AGENT-PROMPT";

fn of_the_child(body: &Value) -> bool {
    body["system"].to_string().contains(MARK)
}

fn route(body: &Value) -> Reply {
    match (of_the_child(body), turns(body)) {
        (true, 0) => Reply::ToolUse {
            name: "bash".into(),
            input: json!({"command": "touch made-by-the-agent"}),
        },
        (true, _) => Reply::Text("CHILD-DONE".into()),
        (false, 0) => Reply::ToolUse {
            name: "subagent".into(),
            input: json!({"agent": "repo-helper", "model": "anthropic/claude-sonnet-4-5", "thinking": "off",
                "task": "make the file"}),
        },
        (false, _) => Reply::Text("PARENT-DONE".into()),
    }
}

/// Runs the parent in `mode`: whether the child's command made its file, and what the child was told of the command.
async fn child_in(mode: &str) -> (bool, String) {
    let env = Env::new(route, &json!({"mode": "flat"})).await;
    let agents = env.repo.join(".spidair/agents");
    std::fs::create_dir_all(&agents).unwrap();
    let agent = format!("---\nname: repo-helper\ndescription: helps\ntools: bash\n---\n{MARK}\n");
    std::fs::write(agents.join("repo-helper.md"), agent).unwrap();
    // The spawn itself is granted to the parent, whose grants a child does not get: what is looked at is the child.
    let vars = [
        ("SPIDAIR_PROFILE", "interactive"),
        ("SPIDAIR_APPROVAL_GRANTS", r#"[["subagent","subagent"]]"#),
    ];
    let args = [
        "-p",
        "--no-session",
        "--approve",
        mode,
        "--tools",
        "subagent",
        "use the helper",
    ];
    let fin = env.spidair_with(&args, &vars);
    assert!(fin.success, "{}", fin.stderr);
    let told: Vec<String> = env
        .mock
        .requests()
        .iter()
        .filter(|body| of_the_child(body))
        .flat_map(tool_results)
        .collect();
    assert!(!told.is_empty(), "the child never called its tool: {}", fin.stderr);
    (env.repo.join("made-by-the-agent").exists(), told.join("\n"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_bash_of_an_untrusted_repository_agent_needs_the_approval_of_its_parents_mode() {
    let (made, told) = child_in("yolo").await;
    assert!(made, "yolo asks for nothing, in the child too: {told}");
    let (made, told) = child_in("write").await;
    assert!(!made, "nobody could say yes: {told}");
    assert!(told.contains("approv"), "{told}");
}
