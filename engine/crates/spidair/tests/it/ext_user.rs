//! User extensions compiled into the binary (`run_cli_with`'s `extra` and `user_manifests`), through the real CLI code.
//!
//! `run_with_args` reads the arguments it is given, and the agent dir comes from the environment, so each case runs
//! this test binary again as a child (`child_run`, selected by `--exact`) with its environment set by the parent. The
//! child calls `spidair::run_with_args` with a test-only user extension (`TestExt`). The parent serves the Anthropic
//! mock in its own runtime, which the child reaches through `models.json`.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use crate::support::mock;

use std::process::{ExitCode, ExitStatus, Output, Stdio};
use std::sync::Arc;

use mock::{Mock, Reply};
use serde_json::{Value, json};
use spidair::ext_host::ExtHost;
use spidair::run_with_args;
use spidair_agent::ToolHook;
use spidair_ext::effect::Effect;
use spidair_ext::event::{EventName, HostEvent};
use spidair_ext::registry::{Cx, Extension};
use spidair_types::ToolOutput;

/// The environment variable that tells the child which command to run. Unset, `child_run` does nothing.
const CASE_VAR: &str = "SPIDAIR_EXT_USER_TEST_CASE";
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in Anthropic model (the mock does not check the name).
const MODEL: &str = "claude-sonnet-4-5";
/// The extension's notice: printed as `[ext test-ext] ...` on stderr in print mode.
const NOTICE: &str = "hello from a user extension";
/// The herdr variables are cleared: a test run inside a herdr pane would otherwise turn the herdr extension on.
const HERDR_VARS: [&str; 6] = [
    "HERDR_ENV",
    "HERDR_BIN_PATH",
    "HERDR_PANE_ID",
    "HERDR_TAB_ID",
    "HERDR_SOCKET_PATH",
    "HERDR_WORKSPACE_ID",
];

/// The manifest of the test extension, as `run_cli_with` takes it. Default-on, so `ext list` shows it active.
const MANIFEST: &str = r#"id = "test-ext"
name = "Test extension"
version = "0.1.0"
api = "^1"
default_on = true
description = "Test-only user extension, compiled into the test binary."
"#;

/// The same test extension with `default_on = false`. A user extension is on anyway (installing is the opt-in), so
/// it must run and show as `active` like the default-on one.
const OPT_IN_MANIFEST: &str = r#"id = "test-ext"
name = "Test extension"
version = "0.1.0"
api = "^1"
default_on = false
description = "Test-only user extension, compiled into the test binary."
"#;

/// The same test extension, but its API requirement `^2` does not admit the host's 1.x: the registry marks it
/// `Incompatible`, so it must not be dispatched and its skip line is printed.
const MANIFEST_API2: &str = r#"id = "test-ext"
name = "Test extension"
version = "0.1.0"
api = "^2"
default_on = true
description = "Test-only user extension, compiled into the test binary."
"#;

/// A second compatible user extension, so a run can show that only the compatible one dispatches.
const OTHER_MANIFEST: &str = r#"id = "other-ext"
name = "Other extension"
version = "0.1.0"
api = "^1"
default_on = true
description = "Test-only user extension, compiled into the test binary."
"#;

/// The skip line for the `^2` test extension, exactly as `run_with_args` prints it on stderr (the host's API version
/// comes from `spidair_ext::API_VERSION`, so a minor bump does not leave this line stale).
const SKIP_API2: &str = "[ext] test-ext needs spidair API ^2, this spidair provides 1.1.0: skipped";

/// A user extension that posts one notice when the agent settles.
struct TestExt;

impl Extension for TestExt {
    fn name(&self) -> &'static str {
        "test-ext"
    }

    fn handles(&self, name: EventName) -> bool {
        name == EventName::AgentSettled
    }

    fn on_event(&mut self, _event: &HostEvent, cx: &mut Cx<'_>) -> Value {
        cx.effects.push(Effect::Notify {
            level: "info".to_owned(),
            message: NOTICE.to_owned(),
        });
        Value::Null
    }
}

/// The same notice as `TestExt`, under another id: `[ext other-ext] ...` on stderr when it runs.
struct OtherExt;

impl Extension for OtherExt {
    fn name(&self) -> &'static str {
        "other-ext"
    }

    fn handles(&self, name: EventName) -> bool {
        name == EventName::AgentSettled
    }

    fn on_event(&mut self, _event: &HostEvent, cx: &mut Cx<'_>) -> Value {
        cx.effects.push(Effect::Notify {
            level: "info".to_owned(),
            message: NOTICE.to_owned(),
        });
        Value::Null
    }
}

/// A user extension that offers one tool: the host lists the tools in load order, which shows where it was loaded.
struct ToolExt;

impl Extension for ToolExt {
    fn name(&self) -> &'static str {
        "tool-ext"
    }

    fn handles(&self, _name: EventName) -> bool {
        false
    }

    fn on_event(&mut self, _event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
        Value::Null
    }

    fn tools(&self) -> Vec<Value> {
        vec![json!({"name": "user_probe", "description": "probe", "parameters": {"type": "object"}})]
    }
}

/// A guard that lets every call through: the host needs one and no call is made.
struct Allow;

impl ToolHook for Allow {
    fn before(&self, _tool: &str, _args: &Value) -> Result<(), String> {
        Ok(())
    }

    fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
        out
    }
}

/// The child: runs the CLI with the case's arguments when the parent set `CASE_VAR`. Otherwise a no-op.
#[test]
fn child_run() {
    let Ok(case) = std::env::var(CASE_VAR) else {
        return;
    };
    let print = vec!["spidair", "-p", "hi"];
    let list = vec!["spidair", "ext", "list"];
    let (args, extra, manifests): (Vec<&str>, Vec<Box<dyn Extension>>, Vec<&'static str>) = match case.as_str() {
        "print" => (print, vec![Box::new(TestExt)], vec![MANIFEST]),
        "list" => (list, vec![Box::new(TestExt)], vec![MANIFEST]),
        "print-opt-in" => (print, vec![Box::new(TestExt)], vec![OPT_IN_MANIFEST]),
        "list-opt-in" => (list, vec![Box::new(TestExt)], vec![OPT_IN_MANIFEST]),
        "print-api2" => (print, vec![Box::new(TestExt)], vec![MANIFEST_API2]),
        "list-api2" => (list, vec![Box::new(TestExt)], vec![MANIFEST_API2]),
        "print-mixed" => (
            print,
            vec![Box::new(TestExt), Box::new(OtherExt)],
            vec![MANIFEST_API2, OTHER_MANIFEST],
        ),
        _ => return,
    };
    // A panic here fails the child, which is what the parents' `status.success()` reads.
    assert_eq!(
        run_with_args(args, extra, manifests),
        ExitCode::SUCCESS,
        "the CLI failed in case {case}"
    );
}

/// Starts the Anthropic mock, which answers every request with "done", and returns its base URL. Its runtime is
/// driven by a thread of its own, because the parent test thread waits for the child.
fn start_mock() -> String {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(Mock::start(|_| Reply::Text("done".to_owned())));
    let url = mock.base_url();
    std::thread::spawn(move || rt.block_on(std::future::pending::<()>()));
    url
}

/// Runs the child for `case`. `disabled` is written as `nativeExtensions.disabled` in the child's settings.
fn run_child(case: &str, disabled: Option<Vec<&str>>) -> (ExitStatus, String, String) {
    let root = tempfile::Builder::new().prefix("ext-user").tempdir().unwrap();
    for dir in ["agent", "cwd", "home", "extensions"] {
        std::fs::create_dir_all(root.path().join(dir)).unwrap();
    }
    let url = start_mock();
    let models = json!({"providers": {"anthropic": {"baseUrl": url, "apiKey": DUMMY_KEY}}});
    std::fs::write(root.path().join("agent/models.json"), models.to_string()).unwrap();
    let mut settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
    if let Some(names) = disabled {
        settings["nativeExtensions"] = json!({"disabled": names});
    }
    std::fs::write(root.path().join("agent/settings.json"), settings.to_string()).unwrap();

    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "ext_user::child_run", "--nocapture", "--test-threads=1"])
        .current_dir(root.path().join("cwd"))
        .env("SPIDAIR_PROFILE", "interactive")
        .env(CASE_VAR, case)
        .env("SPIDAIR_AGENT_DIR", root.path().join("agent"))
        .env("SPIDAIR_EXTENSIONS_DIR", root.path().join("extensions"))
        .env("HOME", root.path().join("home"))
        .isolate_state(&root.path().join("home"))
        .env_remove("SPIDAIR_CONFIG")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_OAUTH_TOKEN")
        .stdin(Stdio::null());
    for var in HERDR_VARS {
        cmd.env_remove(var);
    }
    let Output { status, stdout, stderr } = cmd.output().unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (status, text(&stdout), text(&stderr))
}

#[test]
fn a_user_extension_runs_in_print_mode_after_the_default_on_ones() {
    let (status, stdout, stderr) = run_child("print", None);
    assert!(status.success(), "child failed:\n{stderr}");
    assert!(stdout.contains("done"), "the print run answered: {stdout}");
    assert!(
        stderr.contains(&format!("[ext test-ext] {NOTICE}")),
        "the user extension's notice is on stderr: {stderr}"
    );
    // The order of loading is the order of dispatch: the default-on extensions first.
    let host = Arc::new(ExtHost::new(Arc::new(Allow), &[], vec![Box::new(ToolExt)]));
    let tools: Vec<String> = host.tools().iter().map(|t| t.definition().name).collect();
    assert_eq!(tools, ["afk", "feedback", "user_probe"]);
}

#[test]
fn a_user_extension_named_in_disabled_does_not_run() {
    let (status, stdout, stderr) = run_child("print", Some(vec!["test-ext"]));
    assert!(status.success(), "child failed:\n{stderr}");
    assert!(stdout.contains("done"), "the print run answered: {stdout}");
    assert!(
        !stderr.contains("[ext test-ext]"),
        "a disabled user extension is silent: {stderr}"
    );
    assert!(
        !stderr.contains("unknown extension"),
        "a user name is not unknown: {stderr}"
    );
}

#[test]
fn a_user_extension_that_is_not_default_on_runs_and_lists_active() {
    let (status, stdout, stderr) = run_child("print-opt-in", None);
    assert!(status.success(), "child failed:\n{stderr}");
    assert!(
        stderr.contains(&format!("[ext test-ext] {NOTICE}")),
        "dispatch and `ext list` agree: a non-default-on user extension runs: {stderr}"
    );
    let (status, stdout_list, stderr) = run_child("list-opt-in", None);
    assert!(status.success(), "child failed:\n{stderr}");
    let state = stdout_list
        .lines()
        .map(str::split_whitespace)
        .map(Iterator::collect::<Vec<&str>>)
        .find(|cols| cols.first() == Some(&"test-ext"))
        .map(|cols| cols[2].to_owned());
    assert_eq!(state.as_deref(), Some("active"), "{stdout_list}");
    assert!(stdout.contains("done"), "the print run answered: {stdout}");
}

#[test]
fn ext_list_shows_the_compiled_in_user_extension_active() {
    let (status, stdout, stderr) = run_child("list", None);
    assert!(status.success(), "child failed:\n{stderr}");
    let row: Vec<&str> = stdout
        .lines()
        .map(str::split_whitespace)
        .map(Iterator::collect)
        .find(|cols: &Vec<&str>| cols.first() == Some(&"test-ext"))
        .unwrap_or_else(|| panic!("no test-ext row in:\n{stdout}"));
    // ID VERSION STATE SOURCE DEFAULT-ON
    assert_eq!(row[2], "active", "{row:?}");
    assert_eq!(row[3], "user", "{row:?}");
}

#[test]
fn an_incompatible_user_extension_is_skipped_with_a_message() {
    let (status, stdout, stderr) = run_child("print-api2", None);
    assert!(status.success(), "child failed:\n{stderr}");
    assert!(stdout.contains("done"), "the print run answered: {stdout}");
    assert!(
        stderr.lines().any(|line| line == SKIP_API2),
        "the skip line is on stderr: {stderr}"
    );
    assert!(
        !stderr.contains(&format!("[ext test-ext] {NOTICE}")),
        "an incompatible user extension is not dispatched: {stderr}"
    );
}

#[test]
fn a_compatible_user_extension_still_runs_beside_an_incompatible_one() {
    let (status, stdout, stderr) = run_child("print-mixed", None);
    assert!(status.success(), "child failed:\n{stderr}");
    assert!(stdout.contains("done"), "the print run answered: {stdout}");
    assert!(stderr.lines().any(|line| line == SKIP_API2), "{stderr}");
    assert!(
        stderr.contains(&format!("[ext other-ext] {NOTICE}")),
        "the compatible extension runs: {stderr}"
    );
    assert!(
        !stderr.contains("[ext test-ext]"),
        "the incompatible one does not: {stderr}"
    );
}

#[test]
fn ext_list_shows_an_incompatible_user_extension_as_incompatible() {
    let (status, stdout, stderr) = run_child("list-api2", None);
    assert!(status.success(), "child failed:\n{stderr}");
    let row: Vec<&str> = stdout
        .lines()
        .map(str::split_whitespace)
        .map(Iterator::collect)
        .find(|cols: &Vec<&str>| cols.first() == Some(&"test-ext"))
        .unwrap_or_else(|| panic!("no test-ext row in:\n{stdout}"));
    assert_eq!(row[2], "incompatible", "{row:?}");
}
