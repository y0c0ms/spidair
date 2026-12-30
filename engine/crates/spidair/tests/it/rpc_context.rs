//! `spidair --mode rpc` gets the same prompt preparation as print and line mode: the skills of the package root in the
//! system prompt (or, with skill injection on, the matched skill's text after the user message), and the `<workspace>`
//! brief on the first prompt of the run. Driven end to end: the child is the `spidair` binary, the provider is the
//! Anthropic mock, which records each request body.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::Command;

/// How long the child may take to settle each prompt.
const TIMEOUT: Duration = Duration::from_mins(1);
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in Anthropic model.
const MODEL: &str = "claude-sonnet-4-5";
/// The prompt. The fixture skill's description is this text, so the skill matches it.
const PROMPT: &str = "Reach cluster nodes with kubectl, SSH, sudo and k3s API tokens.";
/// The body of the fixture skill, which must appear in the request when the skill is injected.
const SKILL_BODY: &str = "Fixture body of fixture-access.";
/// The description of the cluster fixture skill (in the system prompt's listing in cluster mode).
const LAB_PROMPT: &str = "Reach cluster nodes with kubectl and k3s.";

/// Temporary dirs and the mock for one test. Removed on drop.
struct Env {
    root: tempfile::TempDir,
    mock: MockAnthropic,
}

impl Env {
    /// Starts the mock (one reply per prompt) and writes an agent dir whose provider points at it. `settings` is
    /// written as the agent's settings.json, next to a user-settings file that turns skill injection on unless
    /// `skill_inject` is false (its default, when the prompt lists the skills instead).
    async fn new(prompts: usize, settings: Value, skill_inject: bool) -> Self {
        let root = tempfile::Builder::new().prefix("rpc-context").tempdir().unwrap();
        for dir in ["agent", "cwd", "home"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let replies = (0..prompts).map(|_| Reply::Text("ok".into())).collect();
        let mock = MockAnthropic::start(replies).await;
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY}}});
        std::fs::write(root.path().join("agent/models.json"), models.to_string()).unwrap();
        let mut merged = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        merged
            .as_object_mut()
            .unwrap()
            .extend(settings.as_object().unwrap().clone());
        std::fs::write(root.path().join("agent/settings.json"), merged.to_string()).unwrap();
        std::fs::write(
            root.path().join("user-settings.json"),
            json!({"skillInject": {"enabled": skill_inject}}).to_string(),
        )
        .unwrap();
        std::fs::write(root.path().join("cwd/README.md"), "Project readme.\n").unwrap();
        // The skills of a package root as the launcher has one: `config/spidair.config.json` names the root, and the
        // folders next to it are the ones the engine and the launcher both read.
        std::fs::create_dir_all(root.path().join("pkg/config")).unwrap();
        std::fs::write(
            root.path().join("pkg/config/spidair.config.json"),
            json!({}).to_string(),
        )
        .unwrap();
        // The matcher scores against the other skills too, so unrelated fixtures sit next to the matching one.
        let skills = root.path().join("pkg/skills");
        write_skill(&skills, "fixture-access", "fixture-access", PROMPT);
        for (i, topic) in [
            "gardening tomatoes basil",
            "baking sourdough bread",
            "knitting wool scarves",
        ]
        .iter()
        .enumerate()
        {
            write_skill(
                &skills,
                &format!("filler-{i}"),
                &format!("filler-{i}"),
                &format!("Notes on {topic}."),
            );
        }
        // Cluster mode's folder, next to the always-loaded one (see `is_cluster_session` in the launcher).
        let lab = root.path().join("pkg/skills-cluster");
        write_skill(&lab, "fixture-lab", "fixture-lab", LAB_PROMPT);
        Self { root, mock }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    /// Starts the binary in rpc mode with `profile` (or none), sends each prompt and waits for it to settle, closes
    /// stdin and returns the request bodies the mock got, in order.
    async fn run_rpc(&self, profile: Option<&str>, prompts: &[&str]) -> Vec<Value> {
        self.run_rpc_with(profile, prompts, &[]).await
    }

    /// Sends raw protocol `commands` in order (waiting for each `response` or `agent_settled`), with `vars` in the
    /// child's environment, and returns every protocol line it wrote.
    async fn run_rpc_commands(&self, commands: &[Value], vars: &[(&str, &str)]) -> Vec<Value> {
        let mut std_cmd = StdCommand::new(bin());
        std_cmd
            .env("SPIDAIR_AGENT_DIR", self.path("agent"))
            .env("HOME", self.path("home"))
            .isolate_state(&self.path("home"))
            .env("SPIDAIR_USER_SETTINGS", self.path("user-settings.json"))
            .env("SPIDAIR_CONFIG", self.path("pkg/config/spidair.config.json"))
            .current_dir(self.path("cwd"))
            .env_remove("SPIDAIR_PROFILE")
            .env_remove("SPIDAIR_SKILLS")
            .env_remove("SPIDAIR_SUBAGENT_DEPTH")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN");
        for (key, value) in vars {
            std_cmd.env(key, value);
        }
        let mut cmd = Command::from(std_cmd);
        cmd.args(["--mode", "rpc", "--no-session"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut seen = Vec::new();
        for command in commands {
            let line = format!("{command}\n");
            stdin.write_all(line.as_bytes()).await.unwrap();
            if tokio::time::timeout(TIMEOUT, await_command(&mut lines, command, &mut seen))
                .await
                .is_err()
            {
                panic!("the command did not answer in time: {command}");
            }
        }
        drop(stdin);
        let status = child.wait().await.unwrap();
        assert!(status.success(), "exit {status:?}");
        seen
    }

    /// [`Env::run_rpc`] with `vars` in the child's environment (they win over the fixture's own).
    async fn run_rpc_with(&self, profile: Option<&str>, prompts: &[&str], vars: &[(&str, &str)]) -> Vec<Value> {
        let mut std_cmd = StdCommand::new(bin());
        std_cmd
            .env("SPIDAIR_AGENT_DIR", self.path("agent"))
            .env("HOME", self.path("home"))
            .isolate_state(&self.path("home"))
            .env("SPIDAIR_USER_SETTINGS", self.path("user-settings.json"))
            .env("SPIDAIR_CONFIG", self.path("pkg/config/spidair.config.json"))
            .current_dir(self.path("cwd"))
            .env_remove("SPIDAIR_PROFILE")
            .env_remove("SPIDAIR_SKILLS")
            .env_remove("SPIDAIR_SUBAGENT_DEPTH")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN");
        if let Some(profile) = profile {
            std_cmd.env("SPIDAIR_PROFILE", profile);
        }
        for (key, value) in vars {
            std_cmd.env(key, value);
        }
        let mut cmd = Command::from(std_cmd);
        cmd.args(["--mode", "rpc", "--no-session"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        for prompt in prompts {
            let line = format!("{}\n", json!({"type": "prompt", "message": prompt}));
            stdin.write_all(line.as_bytes()).await.unwrap();
            tokio::time::timeout(TIMEOUT, wait_settled(&mut lines)).await.unwrap();
        }
        drop(stdin);
        let status = child.wait().await.unwrap();
        assert!(status.success(), "exit {status:?}");
        self.mock.requests()
    }
}

fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// Reads protocol lines until `command` (a prompt's `agent_settled`, else its `response`) is seen.
async fn await_command<R: AsyncBufRead + Unpin>(lines: &mut Lines<R>, command: &Value, seen: &mut Vec<Value>) {
    let id = command["id"].clone();
    let prompt = command["type"] == "prompt";
    while let Some(line) = lines.next_line().await.unwrap() {
        let value: Value = serde_json::from_str(&line).unwrap();
        let done = if prompt {
            value["type"] == "agent_settled"
        } else {
            value["type"] == "response" && value["id"] == id
        };
        seen.push(value);
        if done {
            return;
        }
    }
    panic!("stdout ended before {command}");
}

/// Reads protocol lines until `agent_settled`. A failed response on the way fails the test.
async fn wait_settled<R: AsyncBufRead + Unpin>(lines: &mut Lines<R>) {
    while let Some(line) = lines.next_line().await.unwrap() {
        let v: Value = serde_json::from_str(&line).unwrap();
        assert!(
            v["type"] != "response" || v["success"] != false,
            "prompt failed: {line}"
        );
        if v["type"] == "agent_settled" {
            return;
        }
    }
    panic!("stdout ended before agent_settled");
}

/// A SKILL.md under `root/<dir>` whose description and trigger are `description`.
fn write_skill(root: &Path, dir: &str, name: &str, description: &str) {
    let path = root.join(dir);
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(
        path.join("SKILL.md"),
        format!(
            "---\nname: {name}\ndescription: {description}\ntriggers: [\"{description}\"]\n---\n\
             Fixture body of {name}.\n"
        ),
    )
    .unwrap();
}

/// The text of each user content block of a request, in order (a plain string or text blocks).
fn user_texts(body: &Value) -> Vec<String> {
    let messages = body["messages"].as_array().map(Vec::as_slice).unwrap_or_default();
    messages
        .iter()
        .filter(|m| m["role"] == "user")
        .flat_map(|m| match &m["content"] {
            Value::String(s) => vec![s.clone()],
            Value::Array(blocks) => blocks
                .iter()
                .filter_map(|b| b["text"].as_str().map(str::to_owned))
                .collect(),
            _ => vec![],
        })
        .collect()
}

/// The position of the first user text that holds `needle`.
fn position_of(texts: &[String], needle: &str) -> Option<usize> {
    texts.iter().position(|t| t.contains(needle))
}

/// The system prompt of a request, as text (a plain string or text blocks).
fn system(body: &Value) -> String {
    match &body["system"] {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

#[tokio::test]
async fn headless_profile_briefs_the_first_prompt_and_injects_no_skill() {
    // Headless: the brief is on by default, skill injection is off (the interactive profile keeps it).
    let env = Env::new(2, json!({}), true).await;
    let requests = env.run_rpc(Some("headless"), &[PROMPT, "and again"]).await;
    assert_eq!(requests.len(), 2, "one request per prompt");

    let texts = user_texts(&requests[0]);
    let brief = position_of(&texts, "<workspace>").unwrap_or_else(|| panic!("no brief in {texts:?}"));
    assert!(
        texts[brief].contains(PROMPT),
        "the brief rides on the prompt: {texts:?}"
    );
    assert!(
        position_of(&texts, SKILL_BODY).is_none(),
        "headless injects no skill text: {texts:?}"
    );

    // The brief is for the first prompt of the run only: the second prompt is sent as it is.
    let second = user_texts(&requests[1]);
    let last = second.last().unwrap();
    assert_eq!(last, "and again", "the second prompt carries no brief: {second:?}");
}

#[tokio::test]
async fn brief_setting_off_sends_no_workspace_block() {
    let env = Env::new(1, json!({"workspaceBrief": {"enabled": false}}), true).await;
    let requests = env.run_rpc(Some("headless"), &[PROMPT]).await;
    let texts = user_texts(&requests[0]);
    assert!(
        texts.iter().all(|t| !t.contains("<workspace>")),
        "the brief is off by the saved setting: {texts:?}"
    );
}

#[tokio::test]
async fn brief_setting_on_and_skill_injection_are_separate_in_interactive() {
    // Interactive: the brief is on by default too; the saved setting pins it on. Skill injection (user setting) is
    // separate from the brief and follows the briefed prompt.
    let env = Env::new(1, json!({"workspaceBrief": {"enabled": true}}), true).await;
    let requests = env.run_rpc(Some("interactive"), &[PROMPT]).await;
    let texts = user_texts(&requests[0]);
    let brief = position_of(&texts, "<workspace>").unwrap_or_else(|| panic!("no brief in {texts:?}"));
    assert_eq!(
        position_of(&texts, SKILL_BODY),
        Some(brief + 1),
        "the skill text follows the briefed user message: {texts:?}"
    );
}

#[tokio::test]
async fn the_system_prompt_lists_the_package_roots_skills_when_injection_is_off() {
    // The report: an interactive session in a cluster folder got no skill list at all, while the Node harness lists
    // them. Injection off (its default): the prompt carries Pi's `<skills>` listing of `<root>/skills`, and of
    // `<root>/skills-cluster` in cluster mode, not the cluster folder otherwise.
    let env = Env::new(1, json!({"workspaceBrief": {"enabled": false}}), false).await;
    let requests = env.run_rpc(Some("interactive"), &[PROMPT]).await;
    let prompt = system(&requests[0]);
    let listing = "<skills>\nThe following skills provide specialized instructions for specific tasks.\n\
                   Use the read tool to load a skill's file when the task matches its description.\n";
    assert!(prompt.contains(listing), "{prompt}");
    assert!(prompt.contains("<name>fixture-access</name>"), "{prompt}");
    assert!(
        prompt.contains(&format!("<description>{PROMPT}</description>")),
        "no description: {prompt}"
    );
    // The listing names the file with the platform's own separators.
    let location = Path::new("pkg").join("skills").join("fixture-access").join("SKILL.md");
    assert!(
        prompt.contains(&location.display().to_string()),
        "the listing names the file to read: {prompt}"
    );
    assert!(
        prompt.contains("</skills>\n\n<cwd>"),
        "the listing sits before the working directory: {prompt}"
    );
    assert!(!prompt.contains("<name>fixture-lab</name>"), "cluster is off: {prompt}");
    let texts = user_texts(&requests[0]);
    assert!(
        position_of(&texts, SKILL_BODY).is_none(),
        "injection off: no skill text after the prompt: {texts:?}"
    );

    // Cluster mode adds the cluster folder to the listing.
    // A second process is a conversation of its own (its own session file), not a continuation of the first.
    env.mock.new_session();
    let requests = env
        .run_rpc_with(Some("interactive"), &[PROMPT], &[("SPIDAIR_SKILLS", "cluster")])
        .await;
    let listed = system(requests.last().unwrap());
    assert!(listed.contains("<name>fixture-lab</name>"), "{listed}");
    assert!(listed.contains("<name>fixture-access</name>"), "{listed}");
}

#[tokio::test]
async fn skill_comes_from_the_package_root_without_a_brief() {
    // The interactive profile with the brief switched off by the saved setting (the brief is on by default);
    // injection on, so the skill matched from the package root's `skills/` follows the prompt and the listing is gone.
    let env = Env::new(1, json!({"workspaceBrief": {"enabled": false}}), true).await;
    let requests = env.run_rpc(Some("interactive"), &[PROMPT]).await;
    let texts = user_texts(&requests[0]);
    assert!(
        texts.iter().all(|t| !t.contains("<workspace>")),
        "no brief by the saved setting: {texts:?}"
    );
    let prompt = position_of(&texts, PROMPT).unwrap_or_else(|| panic!("no prompt in {texts:?}"));
    assert_eq!(
        position_of(&texts, SKILL_BODY),
        Some(prompt + 1),
        "the skill text follows the prompt: {texts:?}"
    );
    let system = system(&requests[0]);
    assert!(
        !system.contains("<skills>"),
        "injection on empties the listing: {system}"
    );
}

/// `/new` without a session file gives the conversation a new id, and the hook commands get it from the next prompt on:
/// the id `get_state` names after it, not the one the process started with.
#[tokio::test]
async fn a_new_session_without_a_file_reaches_the_hook_commands() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("hook.jsonl");
    let env = Env::new(
        1,
        json!({"hooks": {"UserPromptSubmit": [{"hooks": [{"type": "command", "command": "cat >> \"$HOOK_LOG\""}]}]}}),
        true,
    )
    .await;
    let seen = env
        .run_rpc_commands(
            &[
                json!({"type": "new_session", "id": "1"}),
                json!({"type": "get_state", "id": "2"}),
                json!({"type": "prompt", "id": "3", "message": "hello"}),
            ],
            &[("HOOK_LOG", log.to_str().unwrap())],
        )
        .await;
    for id in ["1", "2"] {
        let response = seen
            .iter()
            .find(|value| value["type"] == "response" && value["id"] == id)
            .expect("a response");
        assert_eq!(response["success"], true, "{response}");
    }
    let state = seen
        .iter()
        .find(|value| value["type"] == "response" && value["id"] == "2")
        .expect("the get_state response");
    let id = state["data"]["sessionId"].as_str().expect("an id").to_owned();
    let written = std::fs::read_to_string(&log).expect("the hook wrote its input");
    let entries: Vec<Value> = written
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["session_id"], id, "{entries:?}");
}
