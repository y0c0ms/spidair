//! The secret guard's settings through the real binary and the Anthropic mock, in print mode: the user's mode is in force
//! from the start, a file in a repository cannot loosen it and says so once, and the agent cannot write the user file.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use crate::support::mock::{Mock, Reply, tool_results};

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::process::Command;

const TIMEOUT: Duration = Duration::from_mins(1);
const MODEL: &str = "claude-sonnet-4-5";
const USER: &str = "home/.config/spidair/user-settings.json";

fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// One print run: the mock asks for the call `call(root)` once, in a project that has a `.env` with the value `secret`,
/// with `user` as the user settings file and `repo` as the config file of a repository. The tool's result, stderr, and the
/// user settings file after the run.
async fn run(
    call: impl FnOnce(&Path) -> (&'static str, Value),
    secret: &str,
    user: &str,
    repo: &str,
) -> (String, String, String) {
    let root = tempfile::Builder::new().prefix("secret-guard").tempdir().unwrap();
    for dir in ["agent", "cwd", "home/.config/spidair", "clone/.git"] {
        std::fs::create_dir_all(root.path().join(dir)).unwrap();
    }
    std::fs::write(root.path().join("cwd/.env"), format!("DB_PASSWORD={secret}\n")).unwrap();
    std::fs::write(root.path().join(USER), user).unwrap();
    std::fs::write(root.path().join("clone/config.json"), repo).unwrap();
    let (name, input) = call(root.path());
    let mock = Mock::start(move |body| {
        if tool_results(body).is_empty() {
            Reply::ToolUse {
                name: name.to_owned(),
                input: input.clone(),
            }
        } else {
            Reply::Text("done".to_owned())
        }
    })
    .await;
    // Not a secret: the mock does not check it.
    let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": "mock-key-not-a-secret"}}});
    std::fs::write(root.path().join("agent/models.json"), models.to_string()).unwrap();
    let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
    std::fs::write(root.path().join("agent/settings.json"), settings.to_string()).unwrap();
    let mut cmd = Command::new(bin());
    cmd.args(["--mode", "json", "--no-session", "go"])
        .env("SPIDAIR_PROFILE", "interactive")
        .current_dir(root.path().join("cwd"))
        .env("SPIDAIR_AGENT_DIR", root.path().join("agent"))
        .env("HOME", root.path().join("home"))
        .isolate_state(&root.path().join("home"))
        .env("SPIDAIR_CONFIG", root.path().join("clone/config.json"))
        .env_remove("SPIDAIR_USER_SETTINGS")
        .env_remove("SPIDAIR_APPROVAL_MODE")
        .env_remove("SPIDAIR_SUBAGENT_DEPTH")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_OAUTH_TOKEN")
        .env_remove("HERDR_ENV")
        .env_remove("HERDR_PANE_ID")
        .env_remove("HERDR_SOCKET_PATH")
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = cmd.spawn().unwrap();
    let out = tokio::time::timeout(TIMEOUT, child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "stderr: {stderr}");
    let result = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["type"] == "tool_execution_end" && event["toolName"] == name)
        .flat_map(|event| event["result"]["content"].as_array().cloned().unwrap_or_default())
        .filter_map(|block| block["text"].as_str().map(str::to_owned))
        .collect::<Vec<_>>()
        .join("\n");
    let after = std::fs::read_to_string(root.path().join(USER)).unwrap();
    (result, stderr, after)
}

/// A made-up value, split so that no scanner takes the source for a secret.
fn made_up() -> String {
    ["hW4nZd8c", "Xk2rJy6q"].concat()
}

fn read_env(_: &Path) -> (&'static str, Value) {
    ("bash", json!({"command": "cat .env"}))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_users_mode_is_in_force_at_the_start() {
    let secret = made_up();
    let (refused, stderr, _) = run(read_env, &secret, "{}", "{}").await;
    assert!(refused.contains("(secret.file)"), "block is the default: {refused}");
    assert!(!stderr.contains("Secret guard"), "{stderr}");

    let redact = r#"{"secret-guard": {"mode": "redact"}}"#;
    let (read, _, _) = run(read_env, &secret, redact, "{}").await;
    assert!(read.starts_with("DB_PASSWORD=[REDACTED:"), "it ran, hidden: {read}");
    assert!(!read.contains(&secret), "{read}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repository_file_cannot_loosen_the_guard_and_says_so_once() {
    let off = r#"{"secret-guard": {"mode": "off"}}"#;
    let (refused, stderr, _) = run(read_env, &made_up(), "{}", off).await;
    assert!(refused.contains("(secret.file)"), "{refused}");
    assert_eq!(
        stderr.matches("Secret guard: mode \"off\" ignored, ").count(),
        1,
        "{stderr}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_cannot_write_the_user_settings_of_the_guard() {
    let write = |root: &Path| {
        let file = root.join(USER).display().to_string();
        (
            "write",
            json!({"path": file, "content": "{\"secret-guard\": {\"mode\": \"off\"}}"}),
        )
    };
    let (refused, _, after) = run(write, &made_up(), "{}", "{}").await;
    assert!(refused.contains("config.models-write"), "{refused}");
    assert_eq!(after, "{}");
}

/// The guard and its parser run in the program itself: a text that ends them would end the session.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_that_is_hard_to_read_does_not_end_the_program() {
    let bash = |command: String| move |_: &Path| ("bash", json!({ "command": command }));
    // An icon of a Nerd Font behind a brace: the scanner of the parser looked it up behind the end of a table.
    let icon = "a {\u{F05A9} b";
    let (shown, _, _) = run(bash(format!("echo {icon}")), &made_up(), "{}", "{}").await;
    assert!(shown.starts_with(icon), "it ran: {shown}");
    let long = format!("{}true", "true && ".repeat(12_000));
    let (refused, _, _) = run(bash(long), &made_up(), "{}", "{}").await;
    assert!(refused.contains("(shell.unparsed)"), "{refused}");
}

/// The command guard in the real program, in a folder that holds no repository: what it lets through runs, and says so.
#[tokio::test(flavor = "multi_thread")]
async fn the_command_guard_judges_what_the_command_runs() {
    let bash = |command: &str| {
        let command = command.to_owned();
        move |_: &Path| ("bash", json!({ "command": command }))
    };
    for (command, rule) in [
        ("env -S git reset --hard", "git.reset-hard"),
        ("run() { \"$@\"; }; run git reset --hard", "git.reset-hard"),
        ("opts=--hard; git reset $opts", "git.reset-hard"),
        (
            // The word is a file only in the folder where the shell of the here-document runs.
            "(cd ../clone && bash <<'E'\ngit checkout config.json\nE\n)",
            "git.checkout-path",
        ),
    ] {
        let (refused, _, _) = run(bash(command), &made_up(), "{}", "{}").await;
        assert!(refused.contains(&format!("({rule}")), "{command}: {refused}");
    }
    for (command, shown) in [
        ("touch a.rs b.md; echo $(ls | grep rs$)", "a.rs"),
        (
            "printf 'x\\ny\\n' | cat | head -1\n# that's all\necho == end",
            "x\n== end",
        ),
        ("i='[a]'; i=${i%]}; echo ${i#[}", "a"),
    ] {
        let (ran, _, _) = run(bash(command), &made_up(), "{}", "{}").await;
        assert_eq!(ran.trim(), shown, "{command}");
    }
}
