//! Dormant tool bundles in a top-level run, end to end against the real binary (rpc mode, one process per test, two
//! prompts where a test needs one request after another). The model is `claude-haiku-5-5` from the built-in catalog,
//! which declares tools mid-conversation (native): a loaded bundle is declared on the next request, appended after the
//! tools the earlier requests had, so the prefix of the tool list stays stable. The Anthropic mock records the requests.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::Command;

/// How long the child may take for a run.
const TIMEOUT: Duration = Duration::from_mins(1);
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in model that declares tools mid-conversation (native).
const MODEL: &str = "claude-haiku-5-5";
/// The names of the dormant web tools the interactive profile installs (the `web` bundle); a gemini build adds
/// `gemini_answer`, which is declared after them.
///
/// `codex_answer` is not here: it needs an `openai-codex` login in the agent `auth.json`, and these tests' agent dir
/// has none, so the engine does not offer it at all (see `codex_answer_is_offered_only_with_its_login`).
const WEB: [&str; 5] = [
    "web_search",
    "fetch_content",
    "get_search_content",
    "source_check",
    "reuse_scout",
];

/// The operator's pre-split baseline: the token cost (bytes / 4) of the schemas the same first request carried on
/// `origin/main`, measured in `crates/spidair/src/setup.rs::schema_size_of_the_eager_set_before_and_after` (the
/// serialized `ToolDef` of every tool of the interactive profile).
///
/// 15 schemas: the seven core tools (5,270 B: read 716, bash 728, write 462, edit 1,211, ls 441, grep 1,076, find
/// 636), `job`, `tool_search` (320 B), `enable_tools` (336 B), and the tools that were eager before the split:
/// `ask_user_question` 3,769 B, `todo` 1,029 B, `propose_plan` 300 B, `gemini_answer` 564 B (a gemini build only),
/// `set_swarm_mode` 405 B, `recall` 1,186 B -- ~= 12,600 B ~= 3,150 tokens.
///
/// The four-tool core set (`read`, `bash`, `write`, `edit`; `ls`, `grep` and `find` are folded into `bash`, as in
/// Node) and the dormant `job` bundle cut the first request to six schemas: the four core ones plus `tool_search`
/// and `enable_tools`, measured at 4,218 B ~= 1,054 tokens in
/// `the_first_request_offers_the_core_tools_and_the_three_entry_points_only`.
///
/// The entries of a real request are these definitions plus their wire fields (name, description, schema as sent), a
/// few percent larger, so the guard below is on the strict side of the operator's figure.
///
/// The core set must stay at least 1,000 tokens under it (`tokens + 1000 <= BASELINE_TOKENS` in
/// `the_first_request_offers_the_core_tools_and_the_three_entry_points_only`): a schema that leaks back into the
/// eager set fails the test.
const BASELINE_TOKENS: usize = 3_150;

fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// The mock and the agent dir for one test. Removed on drop.
struct Env {
    root: tempfile::TempDir,
    mock: MockAnthropic,
}

impl Env {
    /// Starts the mock with `script` and writes an agent dir whose provider points at it.
    async fn new(script: Vec<Reply>) -> Self {
        let root = tempfile::Builder::new().prefix("lazy-tools-e2e").tempdir().unwrap();
        for dir in ["agent", "cwd", "home"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let mock = MockAnthropic::start(script).await;
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY}}});
        std::fs::write(root.path().join("agent/models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        std::fs::write(root.path().join("agent/settings.json"), settings.to_string()).unwrap();
        crate::support::declare_browser(&root.path().join("agent"));
        Self { root, mock }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    /// Runs rpc mode, sends each prompt once the previous run settled, and returns the recorded requests.
    async fn run(&self, prompts: &[&str]) -> Vec<Value> {
        let mut cmd = Command::new(bin());
        cmd.args(["--mode", "rpc", "--no-session"])
            .current_dir(self.path("cwd"))
            .env("SPIDAIR_AGENT_DIR", self.path("agent"))
            .env("HOME", self.path("home"))
            .isolate_state(&self.path("home"))
            .env("SPIDAIR_CONFIG", self.path("no-config.json"))
            // The eager and lazy tool set of the interactive profile (headless offers four tools).
            .env("SPIDAIR_PROFILE", "interactive")
            .env_remove("SPIDAIR_SUBAGENT_DEPTH")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN")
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
            // A run an extension starts when this one settles (away mode's messages) must end before the next prompt.
            while let Ok(Ok(Some(_))) = tokio::time::timeout(Duration::from_millis(1500), lines.next_line()).await {}
        }
        drop(stdin);
        let status = child.wait().await.unwrap();
        assert!(status.success(), "exit {status:?}");
        self.mock.requests()
    }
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

/// The tool names offered in one request.
/// The last turn of a request that has content. An effort marker (a directive-only system turn, with `output_config`) comes
/// after it, at the end of a model that takes mid-conversation effort.
fn last_content_turn(request: &Value) -> Value {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|m| m.get("output_config").is_none())
        .unwrap()
        .clone()
}

/// The tools a request offers the model, in declaration order: the request-level list (without the hidden deferred
/// placeholder), then each tool a mid-conversation `tool_addition` block defines (native tool changes keep the
/// request-level list fixed and add later tools there, so the cached prefix survives).
fn tool_names(request: &Value) -> Vec<String> {
    let mut names: Vec<String> = request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["defer_loading"] != Value::Bool(true))
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    let messages = request["messages"].as_array().map_or(&[][..], Vec::as_slice);
    let blocks = messages
        .iter()
        .flat_map(|m| m["content"].as_array().map_or(&[][..], Vec::as_slice));
    names.extend(
        blocks
            .filter(|b| b["type"] == "tool_addition")
            .filter_map(|b| b["tool"]["definition"]["name"].as_str().map(str::to_owned)),
    );
    names
}

/// The operator's measurement of one request: every entry of `request["tools"]`, JSON-serialized, over 4 (the bytes
/// to tokens estimate the operator uses). Prints `schemas: N tools, B bytes, ~T tokens` and returns T.
fn schema_tokens(request: &Value) -> usize {
    let tools = request["tools"].as_array().map_or(&[][..], Vec::as_slice);
    let bytes: usize = tools.iter().map(|tool| tool.to_string().len()).sum();
    let tokens = bytes / 4;
    eprintln!("schemas: {} tools, {bytes} bytes, ~{tokens} tokens", tools.len());
    for tool in tools {
        let name = tool["name"].as_str().unwrap_or("?");
        let size = tool.to_string().len();
        eprintln!("  {name:<22} {size:>6} bytes  ~{:>5} tokens", size / 4);
    }
    tokens
}

#[tokio::test]
async fn the_first_request_offers_the_core_tools_and_the_three_entry_points_only() {
    let env = Env::new(vec![Reply::Text("ok".into())]).await;
    let requests = env.run(&["hi"]).await;
    assert_eq!(requests.len(), 1);
    let names = tool_names(&requests[0]);
    // The four core tools, in the order the engine builds them (`setup::tools`), then the two lazy entry points.
    // `use_tool` is not there: this model declares tools mid-conversation (native), so it needs no dispatcher. Nothing
    // else is declared: `ls`, `grep` and `find` are folded into `bash` (Node offers no such tools) and every other
    // tool, `job` included, is dormant in a bundle.
    assert_eq!(
        names,
        [
            "read",
            "bash",
            "write",
            "edit",
            "todo",
            "afk",
            "feedback",
            "tool_search",
            "enable_tools"
        ],
        "the core tools (and `todo`, `afk` and `feedback`, which are declared on every request), then the entry points, no dormant tool"
    );
    // The folded three and the dormant `job` are absent from the first request: the operator's steer is that bash
    // carries ls, grep and find (Node's tool list and its bash snippet), and that `job` only costs a bundle.
    for absent in ["ls", "grep", "find", "job"] {
        assert!(
            !names.iter().any(|n| n == absent),
            "{absent} must not be offered (folded into bash or dormant): {names:?}"
        );
    }
    // The bash schema is the one that now carries the three: its description says so.
    let bash = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "bash")
        .expect("bash is offered");
    let description = bash["description"].as_str().unwrap_or_default();
    assert!(
        description.starts_with("Execute bash commands (ls, grep, find, etc.)"),
        "bash's description carries the folded three: {description}"
    );
    // `todo` is not in this list: it is always declared (Node keeps it out of its bundles), so it is never dormant.
    // `afk` and `feedback` are not here: they are the default-on extensions' tools, declared on every request as in
    // Node, so a model that knows `afk` can call it without loading a bundle first (see `spidair_lazy::ALWAYS_TOOLS`).
    for dormant in [
        "propose_plan",
        "ask_user_question",
        "gemini_answer",
        "recall",
        "subagent",
        "contact_supervisor",
        "set_swarm_mode",
        "web_search",
        "fetch_content",
        "get_search_content",
        "codex_answer",
        "use_tool",
    ] {
        assert!(
            !names.iter().any(|n| n == dormant),
            "{dormant} is dormant and must stay out: {names:?}"
        );
    }
    // The operator's measurement: the schemas of this request against the pre-split baseline (see
    // BASELINE_TOKENS). The split must keep at least 1,000 tokens out of every request, so a schema that leaks back
    // into the eager set fails here.
    let tokens = schema_tokens(&requests[0]);
    assert!(
        tokens + 1_000 <= BASELINE_TOKENS,
        "the core request costs ~{tokens} tokens, and the pre-split baseline was {BASELINE_TOKENS}: the split must \
         keep at least 1,000 tokens out"
    );
}

#[tokio::test]
async fn a_prompt_that_names_a_bundle_declares_its_tools_on_the_next_request_after_the_earlier_ones() {
    let env = Env::new(vec![Reply::Text("first".into()), Reply::Text("second".into())]).await;
    let requests = env.run(&["hi", "search the web for the LTS version"]).await;
    assert_eq!(requests.len(), 2);
    let (before, after) = (tool_names(&requests[0]), tool_names(&requests[1]));
    assert!(!WEB.iter().any(|w| before.iter().any(|n| n == w)), "{before:?}");
    assert!(
        after.starts_with(&before),
        "the earlier tools keep their positions: {after:?}"
    );
    let appended = &after[before.len()..];
    assert!(WEB.iter().all(|w| appended.iter().any(|n| n == w)), "{appended:?}");
}

#[tokio::test]
async fn a_bare_web_in_the_prompt_loads_the_web_bundle() {
    // The bundle id is a trigger too (`Bundle::standard` appends it), so the standalone word "web" loads the bundle
    // even though no frozen phrase is the bare word.
    let env = Env::new(vec![Reply::Text("first".into()), Reply::Text("second".into())]).await;
    let requests = env.run(&["hi", "what does the web say about it"]).await;
    assert_eq!(requests.len(), 2);
    let (before, after) = (tool_names(&requests[0]), tool_names(&requests[1]));
    assert!(!WEB.iter().any(|w| before.iter().any(|n| n == w)), "{before:?}");
    assert!(
        after.starts_with(&before),
        "the earlier tools keep their positions: {after:?}"
    );
    // The bundle's tools in the order the engine declares them (its definition order, which is what Node's
    // `bundleTools` produces too: it filters the installed list, it does not reorder by the bundle table).
    // `source_check` is registered with the search tools, after them. A gemini build installs `gemini_answer` as well,
    // declared last; `codex_answer` needs the `openai-codex` login this agent dir does not have, so the web bundle does
    // not carry it (see [`WEB`]).
    let mut expected: Vec<String> = vec![
        "web_search".to_owned(),
        "fetch_content".to_owned(),
        "get_search_content".to_owned(),
        "source_check".to_owned(),
        "reuse_scout".to_owned(),
    ];
    if cfg!(feature = "gemini") {
        expected.push("gemini_answer".to_owned());
    }
    assert_eq!(
        after[before.len()..],
        expected,
        "the web bundle is declared after the prefix"
    );
}

/// `codex_answer` cannot run without an `openai-codex` login, and the engine leaves a tool that cannot run out of the
/// bundles it offers. With the login in the agent `auth.json` the tool is offered and declared with the rest of `web`.
#[tokio::test]
async fn codex_answer_is_offered_only_with_its_login() {
    let env = Env::new(vec![Reply::Text("first".into()), Reply::Text("second".into())]).await;
    std::fs::write(
        env.path("agent/auth.json"),
        json!({
            "openai-codex": {"type": "oauth", "access": "not-a-real-token", "refresh": "not-a-real-token",
                             "expires": 4_102_444_800_000_i64}
        })
        .to_string(),
    )
    .unwrap();
    let requests = env.run(&["hi", "search the web for the LTS version"]).await;
    assert_eq!(requests.len(), 2);
    let after = tool_names(&requests[1]);
    assert!(
        after.contains(&"codex_answer".to_owned()),
        "with the login, codex_answer rides the web bundle: {after:?}"
    );
    // The menu of `enable_tools` lists it as a tool of `web`.
    let enable = requests[1]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "enable_tools")
        .expect("enable_tools is offered");
    let description = enable["description"].as_str().unwrap_or_default();
    assert!(
        description.contains("codex_answer"),
        "the web bundle's line names its tools: {description}"
    );
}

#[tokio::test]
async fn a_prompt_that_asks_the_user_loads_the_ask_user_bundle() {
    // The `ask_user` bundle (its phrase "ask me a question"); the id is deliberately not the bare word "ask", which
    // nearly every prompt carries.
    let env = Env::new(vec![Reply::Text("first".into()), Reply::Text("second".into())]).await;
    let requests = env.run(&["hi", "ask me a question before you edit"]).await;
    assert_eq!(requests.len(), 2);
    let (before, after) = (tool_names(&requests[0]), tool_names(&requests[1]));
    assert!(
        !before.iter().any(|n| n == "ask_user_question"),
        "ask_user_question starts dormant: {before:?}"
    );
    assert!(
        after.starts_with(&before),
        "the earlier tools keep their positions: {after:?}"
    );
    assert_eq!(
        after[before.len()..],
        ["ask_user_question"],
        "the ask_user bundle is declared after the prefix"
    );
}

#[tokio::test]
async fn a_prompt_that_names_job_loads_the_job_bundle() {
    // `job` is no longer a core tool: it rides a dormant single-tool bundle whose id is its own name (Rust's bash has
    // no auto-background threshold, so only an explicit `background: true` starts a job). The bare word `job`, or one
    // of its phrases ("job status"), loads the bundle, and a native model gets it declared on the next request.
    let env = Env::new(vec![Reply::Text("first".into()), Reply::Text("second".into())]).await;
    let requests = env.run(&["hi", "check the job status"]).await;
    assert_eq!(requests.len(), 2);
    let (before, after) = (tool_names(&requests[0]), tool_names(&requests[1]));
    assert!(!before.contains(&"job".to_owned()), "job starts dormant: {before:?}");
    assert!(
        after.starts_with(&before),
        "the earlier tools keep their positions: {after:?}"
    );
    assert_eq!(
        after[before.len()..],
        ["job"],
        "the job bundle is appended after the prefix"
    );
}

#[tokio::test]
async fn enable_tools_declares_the_bundle_appended_after_the_prefix() {
    let script = vec![Reply::ToolUse {
        id: "toolu_enable".into(),
        name: "enable_tools".into(),
        input: json!({"bundle": "subagent"}),
        then_text: "done".into(),
    }];
    let env = Env::new(script).await;
    let requests = env.run(&["hi"]).await;
    assert_eq!(requests.len(), 2, "the tool call, then the reply");
    let (before, after) = (tool_names(&requests[0]), tool_names(&requests[1]));
    assert!(after.starts_with(&before), "prefix unchanged: {after:?}");
    let appended = &after[before.len()..];
    assert!(appended.iter().any(|n| n == "subagent"), "{appended:?}");
    assert!(!WEB.iter().any(|w| appended.iter().any(|n| n == w)), "{appended:?}");
}

/// `reuse_scout` is dormant in the `web` bundle; `tool_search` finds it by the words a model would use before
/// designing something of its own (engine/reuse-scout-spidair).
#[tokio::test]
async fn tool_search_finds_reuse_scout_for_library_already_exists_alternative() {
    for query in ["library", "already exists", "alternative"] {
        let script = vec![Reply::ToolUse {
            id: "toolu_find".into(),
            name: "tool_search".into(),
            input: json!({"query": query}),
            then_text: "done".into(),
        }];
        let env = Env::new(script).await;
        let requests = env.run(&["hi"]).await;
        assert_eq!(requests.len(), 2, "{query}: the tool call, then the reply");
        let second = requests[1].to_string();
        assert!(
            second.contains("reuse_scout"),
            "{query}: tool_search did not find reuse_scout: {second}"
        );
    }
}

/// Runs print mode once with the session file `session` (created by the first run, resumed by the next) and `prompt`.
async fn print_run(env: &Env, session: &std::path::Path, prompt: &str) {
    // Async: the mock answers on this runtime, so a blocking wait would stall it.
    let out = Command::new(bin())
        .args(["-p", "--session"])
        .arg(session)
        .arg(prompt)
        .current_dir(env.path("cwd"))
        .env("SPIDAIR_AGENT_DIR", env.path("agent"))
        .env("HOME", env.path("home"))
        .isolate_state(&env.path("home"))
        .env("SPIDAIR_CONFIG", env.path("no-config.json"))
        .env("SPIDAIR_PROFILE", "interactive")
        // A closed port: the search fails at once and never reaches a real SearXNG.
        .env("SPIDAIR_SEARXNG_URL", "http://127.0.0.1:9")
        .env_remove("SPIDAIR_SUBAGENT_DEPTH")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_OAUTH_TOKEN")
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[tokio::test]
async fn a_resumed_session_keeps_the_bundle_it_loaded_and_calls_its_tool() {
    // Run 1 loads the web bundle with enable_tools; run 2 resumes the same session file. Its first request declares
    // web_search (native model: loaded tools are declared at once), and the model's web_search call is run.
    let script = vec![
        Reply::ToolUse {
            id: "toolu_enable".into(),
            name: "enable_tools".into(),
            input: json!({"bundle": "web"}),
            then_text: "loaded".into(),
        },
        Reply::ToolUse {
            id: "toolu_web".into(),
            name: "web_search".into(),
            input: json!({"query": "lts"}),
            then_text: "done".into(),
        },
    ];
    let env = Env::new(script).await;
    let session = env.path("session.jsonl");
    print_run(&env, &session, "hi").await;
    assert_eq!(
        env.mock.requests().len(),
        2,
        "run 1: the enable_tools call, then the reply"
    );
    // Run 2 is a new process on the same session: its first request keeps the tool list of run 1 (the loaded bundle is
    // a mid-conversation addition at the place run 1 recorded, see docs/engine/changes/2026-12-11-resume-keeps-cache.md).
    print_run(&env, &session, "again").await;
    let requests = env.mock.requests();
    // The search fails at once (closed port), within the job grace: its error comes back in the next request as the
    // call's own result, not as a receipt followed by a delivery (a slow DuckDuckGo fallback may still make it a job).
    assert!(
        requests.len() >= 4,
        "run 2: the web_search call, its result, then the reply"
    );
    assert!(!tool_names(&requests[0]).contains(&"web_search".to_owned()));
    assert!(
        tool_names(&requests[2]).contains(&"web_search".to_owned()),
        "{:?}",
        tool_names(&requests[2])
    );
    let receipt = last_content_turn(&requests[3]).to_string();
    assert!(
        receipt.contains("toolu_web") && receipt.contains("web_search"),
        "{receipt}"
    );
    assert!(
        !receipt.contains("not found"),
        "web_search ran (not refused as unknown): {receipt}"
    );
}

/// The bytes of a request's prefix up to its first `messages` messages, as the provider sent them: the system prompt,
/// the tool list and the messages. A cache hit needs these bytes to be identical in the next request.
fn prefix_bytes(request: &Value, messages: usize) -> String {
    let conversation = request["messages"].as_array().map_or(&[][..], Vec::as_slice);
    let head = &conversation[..messages.min(conversation.len())];
    format!(
        "{}\n{}\n{}",
        without_markers(&request["system"]),
        without_markers(&request["tools"]),
        without_markers(&Value::Array(head.to_vec()))
    )
}

/// The value with every `cache_control` marker removed: the rolling marker moves to the newest message of each
/// request, and a marker is no part of the cached content (the provider's bust check ignores it too).
fn without_markers(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let kept: serde_json::Map<String, Value> = map
                .iter()
                .filter(|(k, _)| k.as_str() != "cache_control")
                .map(|(k, v)| (k.clone(), serde_json::from_str(&without_markers(v)).unwrap()))
                .collect();
            Value::Object(kept).to_string()
        }
        Value::Array(items) => {
            let kept: Vec<Value> = items
                .iter()
                .map(|v| serde_json::from_str(&without_markers(v)).unwrap())
                .collect();
            Value::Array(kept).to_string()
        }
        other => other.to_string(),
    }
}

/// The request prefix is append-only across a session that goes away and back, loads bundles, and calls the tools
/// they bring: each request must reproduce every byte of the previous request, up to its last message, so the
/// cache of that request is read. Away mode is turned on by the model's `afk` call and off by the user's next prompt.
#[tokio::test]
async fn cache_prefix_stability() {
    let script = vec![
        // "hi": the first request.
        Reply::Text("first".into()),
        // Away mode on: the model calls `afk`, then answers.
        Reply::ToolUse {
            id: "toolu_afk".into(),
            name: "afk".into(),
            input: json!({"note": "back later"}),
            then_text: "away on".into(),
        },
        // The user is back: the prompt ends away mode. A plain reply.
        Reply::Text("welcome back".into()),
        // Deferred tools load: the ask_user bundle, then the subagent bundle, then a turn.
        Reply::ToolUse {
            id: "toolu_ask".into(),
            name: "enable_tools".into(),
            input: json!({"bundle": "ask_user"}),
            then_text: "ask loaded".into(),
        },
        Reply::ToolUse {
            id: "toolu_sub".into(),
            name: "enable_tools".into(),
            input: json!({"bundle": "subagent"}),
            then_text: "subagent loaded".into(),
        },
        Reply::Text("plain turn".into()),
        Reply::Text("another turn".into()),
    ];
    let env = Env::new(script).await;
    let requests = env
        .run(&[
            "hi",
            "I am leaving, away mode on",
            "I am back",
            "ask me a question before you edit",
            "enable the subagent tools",
            "how is it going",
            "and now",
        ])
        .await;
    assert!(requests.len() >= 8, "{} requests", requests.len());
    for (k, pair) in requests.windows(2).enumerate() {
        let (prev, next) = (&pair[0], &pair[1]);
        let kept = prev["messages"].as_array().map_or(0, Vec::len);
        let (a, b) = (prefix_bytes(prev, kept), prefix_bytes(next, kept));
        if a != b {
            let at = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
            let clip = |s: &str| s.chars().skip(at.saturating_sub(120)).take(260).collect::<String>();
            panic!(
                "request {} changed the prefix of request {} (messages 0..{kept}) at byte {at}:\n  old: {}\n  new: {}",
                k + 1,
                k,
                clip(&a),
                clip(&b)
            );
        }
    }
}
