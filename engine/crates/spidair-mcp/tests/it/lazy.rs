//! Lazy bundles: definitions come from the cache, servers start on first use, and the cache is stale when the spec
//! changes. Against the fake stdio server. Start counts come from a wrapper script that appends a line each time it
//! runs (unix only); a tripwire script proves that nothing runs at all.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use spidair_mcp::bundle::{McpBundle, bundles};
use spidair_mcp::config::McpConfig;
use spidair_types::{ContentBlock, Tool, ToolContext, ToolOutcome, ToolOutput};

/// The fake server: nextest's runtime path first (an archived run happens on another machine, where the build's path
/// does not exist), else the build's.
fn fake() -> String {
    std::env::var("NEXTEST_BIN_EXE_spidair-mcp-fake-server")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair-mcp-fake-server").to_owned())
}

const FAKE_TOOLS: [&str; 5] = [
    "mcp__fake__add",
    "mcp__fake__echo",
    "mcp__fake__fail",
    "mcp__fake__image",
    "mcp__fake__slow",
];

#[expect(clippy::expect_used, reason = "test helper: a bad fixture should fail the test")]
fn config(server: &Value) -> McpConfig {
    McpConfig::parse(&json!({ "mcpServers": { "fake": server } }).to_string()).expect("config parses")
}

fn fake_config(env: &Value) -> McpConfig {
    config(&json!({"command": fake(), "env": env}))
}

/// The bundles of `cfg` with caches in `cache`; the OAuth dir is its sibling (these stdio servers never read it).
fn bundles_at(cfg: &McpConfig, cache: &Path) -> Vec<McpBundle> {
    bundles(cfg, cache, &cache.with_file_name("mcp-auth"))
}

fn names(bundle: &McpBundle) -> Vec<String> {
    let mut names: Vec<String> = bundle.definitions().into_iter().map(|d| d.name).collect();
    names.sort();
    names
}

fn fake_names() -> Vec<String> {
    FAKE_TOOLS.iter().map(|s| (*s).to_owned()).collect()
}

fn find<'a>(tools: &'a [Arc<dyn Tool>], name: &str) -> &'a Arc<dyn Tool> {
    tools
        .iter()
        .find(|t| t.definition().name == name)
        .unwrap_or_else(|| panic!("no tool {name}"))
}

fn text_of(outcome: ToolOutcome) -> String {
    match outcome {
        ToolOutcome::Done(ToolOutput { content, .. }) => content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text(t) => Some(t.text.as_str()),
                _ => None,
            })
            .collect(),
        ToolOutcome::Pending(job) => panic!("expected Done, got Pending {}", job.receipt),
    }
}

/// Runs `command` as a shell script in `dir`, named `name`, and returns its path.
#[cfg(unix)]
#[expect(clippy::expect_used, reason = "test helper: a failed fixture should fail the test")]
fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write script");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

/// A wrapper that records each start in `dir/starts` and then runs the fake server. Returns (wrapper, marker).
#[cfg(unix)]
fn counting_wrapper(dir: &Path) -> (PathBuf, PathBuf) {
    let marker = dir.join("starts");
    let body = format!("echo start >> '{}'\nexec '{}' \"$@\"", marker.display(), fake());
    (script(dir, "wrap.sh", &body), marker)
}

/// How many times the wrapper has started the server.
#[cfg(unix)]
fn starts(marker: &Path) -> usize {
    std::fs::read_to_string(marker).map_or(0, |text| text.lines().count())
}

/// Lists the fake server through `bundle` (starts it when there is no cache) and writes the cache.
#[expect(clippy::expect_used, reason = "test helper: a failed listing should fail the test")]
async fn list_once(cfg: &McpConfig, cache: &Path) {
    let bundle = bundles_at(cfg, cache).pop().expect("one bundle");
    bundle.load(false).await.expect("listed");
}

#[cfg(unix)]
#[tokio::test]
async fn building_and_reading_definitions_starts_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tripwire = dir.path().join("ran");
    let command = script(
        dir.path(),
        "tripwire.sh",
        &format!("touch '{}'\nexit 1", tripwire.display()),
    );
    let cache = dir.path().join("mcp-cache");
    let cfg = config(&json!({"command": command.display().to_string()}));

    let list = bundles_at(&cfg, &cache);
    assert_eq!(list.len(), 1);
    assert!(list[0].definitions().is_empty(), "no cache, no definitions");
    assert!(!tripwire.exists(), "the server command must not run");
    assert!(!cache.exists(), "no cache directory is created");
}

#[tokio::test]
async fn definitions_come_from_the_cache_without_starting_the_server() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = dir.path().join("mcp-cache");
    let cfg = fake_config(&json!({}));
    list_once(&cfg, &cache).await;

    // A new process-free view of the same config: five definitions, no server.
    let list = bundles_at(&cfg, &cache);
    assert_eq!(names(&list[0]), fake_names());
    let echo = list[0]
        .definitions()
        .into_iter()
        .find(|d| d.name == "mcp__fake__echo")
        .expect("echo");
    assert_eq!(echo.description, "Echo the text back");
    assert_eq!(echo.parameters["required"], json!(["text"]));
}

#[cfg(unix)]
#[tokio::test]
async fn definitions_do_not_start_the_server_after_a_listing_load() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = dir.path().join("mcp-cache");
    let (wrapper, marker) = counting_wrapper(dir.path());
    let cfg = config(&json!({"command": wrapper.display().to_string()}));

    let first = bundles_at(&cfg, &cache);
    first[0].load(false).await.expect("listed");
    assert_eq!(starts(&marker), 1, "the first load lists, which starts the server once");

    let second = bundles_at(&cfg, &cache);
    assert_eq!(names(&second[0]), fake_names());
    assert_eq!(starts(&marker), 1, "definitions from the cache start nothing");
}

#[tokio::test]
async fn changed_spec_makes_the_cache_stale() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = dir.path().join("mcp-cache");
    list_once(&fake_config(&json!({"K": "1"})), &cache).await;

    let changed = fake_config(&json!({"K": "2"}));
    let list = bundles_at(&changed, &cache);
    assert!(list[0].definitions().is_empty(), "a changed env value is a stale cache");

    // Loading the changed spec lists again and the cache matches it from then on.
    let tools = list[0].load(false).await.expect("listed");
    assert_eq!(tools.len(), 5);
    assert_eq!(names(&bundles_at(&changed, &cache)[0]), fake_names());
}

#[tokio::test]
async fn cache_holds_no_secret_values() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = dir.path().join("mcp-cache");
    let secret = "QZX-SECRET-ENV-9";
    let cfg = fake_config(&json!({"TOKEN": secret}));
    list_once(&cfg, &cache).await;

    let text = std::fs::read_to_string(cache.join("fake.json")).expect("cache file");
    assert!(!text.contains("QZX-SECRET-ENV-9"), "{text}");
    assert!(text.contains("\"echo\""), "the tools are cached: {text}");
}

#[cfg(unix)]
#[tokio::test]
async fn refresh_relists_and_rewrites_the_cache() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = dir.path().join("mcp-cache");
    let (wrapper, marker) = counting_wrapper(dir.path());
    let cfg = config(&json!({"command": wrapper.display().to_string()}));
    list_once(&cfg, &cache).await;
    assert_eq!(starts(&marker), 1);

    // Poison the cache with an empty tool list under the same fingerprint.
    let path = cache.join("fake.json");
    let mut file: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
    file["tools"] = json!([]);
    std::fs::write(&path, file.to_string()).expect("poison");

    let bundle = &bundles_at(&cfg, &cache)[0];
    assert!(
        bundle.load(false).await.expect("from cache").is_empty(),
        "the poisoned cache is used"
    );
    assert_eq!(starts(&marker), 1, "a cache hit starts nothing");

    let tools = bundle.load(true).await.expect("relisted");
    assert_eq!(tools.len(), 5);
    assert_eq!(starts(&marker), 2, "refresh starts the server to list");
    let rewritten: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
    assert_eq!(
        rewritten["tools"].as_array().map(Vec::len),
        Some(5),
        "the cache is rewritten"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_tool_of_a_loaded_bundle_starts_the_server_on_first_call_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = dir.path().join("mcp-cache");
    let (wrapper, marker) = counting_wrapper(dir.path());
    let cfg = config(&json!({"command": wrapper.display().to_string()}));
    list_once(&cfg, &cache).await;
    let before = starts(&marker);

    let bundle = &bundles_at(&cfg, &cache)[0];
    let tools = bundle.load(false).await.expect("from cache");
    assert_eq!(starts(&marker), before, "loading from the cache starts nothing");

    let echo = find(&tools, "mcp__fake__echo");
    let first = echo
        .execute("c1".into(), json!({"text": "one"}), ToolContext::default())
        .await
        .expect("no engine error");
    assert_eq!(text_of(first), "one");
    assert_eq!(starts(&marker), before + 1, "the first call starts the server");

    let second = echo
        .execute("c2".into(), json!({"text": "two"}), ToolContext::default())
        .await
        .expect("no engine error");
    assert_eq!(text_of(second), "two");
    assert_eq!(starts(&marker), before + 1, "the second call reuses the connection");
}

/// A cache file that cannot be written (a full disk, a read-only directory) still leaves the listed tools to the
/// session; only the next start lists again.
#[tokio::test]
async fn a_cache_that_cannot_be_written_keeps_the_listed_tools() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = dir.path().join("mcp-cache");
    std::fs::write(&cache, "a plain file where the cache directory should be").expect("write");
    let cfg = fake_config(&json!({}));
    let bundle = bundles_at(&cfg, &cache).pop().expect("one bundle");
    let tools = bundle.load(false).await.expect("the tools are listed");
    let mut got: Vec<String> = tools.iter().map(|t| t.definition().name).collect();
    got.sort();
    assert_eq!(got, fake_names());
}
