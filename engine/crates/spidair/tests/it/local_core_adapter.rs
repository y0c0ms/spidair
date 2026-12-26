//! The local core adapter (`engine/adapters/gemini-direct/engine-adapter.mjs`, run by `node`) as an external provider,
//! through the real `spidair` binary, with a fake core (`engine/tools/fake-gemini-direct`, no network, no sign-in):
//! the shared scenarios of `external_provider_e2e` (text, reasoning, tool round trip, error, cancel, crash and
//! restart, model list), the login over the protocol, the no-op without the core, and `--declare` / `--install`.
//! The provider declaration is the output of `--declare`, so its name and args are what a user gets. Tests skip with
//! a message when `node` is not on `PATH`.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::support::external_provider::{Env, Expect, Provider, WAIT};
use crate::support::plain_canonical;

fn adapter() -> PathBuf {
    plain_canonical(
        &Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
            .join("../../adapters/gemini-direct/engine-adapter.mjs"),
    )
}

fn fake_core() -> PathBuf {
    plain_canonical(
        &Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
            .join("../../tools/fake-gemini-direct"),
    )
}

/// Runs `node <adapter> <flag>` with a home and a core dir.
fn run_adapter(flag: &str, core: &Path, home: &Path) -> (Option<i32>, String, String) {
    let out = Command::new("node")
        .arg(adapter())
        .arg(flag)
        .env("GEMINI_DIRECT_DIR", core)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn node_missing() -> bool {
    Provider::new("probe", "node", &[], expect("probe")).command_missing()
}

fn expect(name: &str) -> Expect {
    Expect {
        model: format!("{name}/echo"),
        model_ids: vec!["echo".into(), "echo-vision".into()],
        echo_prefix: "echo: ".into(),
        fail_prompt: "fail".into(),
        fail_text: "fake failure".into(),
        slow_prompt: "slow".into(),
        crash_prompt: "crash".into(),
        // `ls`, `grep` and `find` are folded into `bash`, so a one-tool round trip goes through `bash`.
        tool_prompt: r#"call bash {"command":"ls"}"#.into(),
        tool_answer_prefix: "tool result:".into(),
        reasoning_for_hi: "thinking about: hi".into(),
        log_var: Some("FAKE_CORE_LOG".into()),
        stream_log_prefix: "stream ".into(),
        cancel_log_prefix: "cancel ".into(),
        pid_log_marker: "fake core started pid ".into(),
    }
}

/// The declaration `--declare` prints with the fake core.
fn declared() -> Value {
    let home = tempfile::tempdir().unwrap();
    let (code, out, err) = run_adapter("--declare", &fake_core(), home.path());
    assert_eq!(code, Some(0), "{err}");
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"))
}

/// The provider a user gets from `--declare` (without the model list, so the engine asks the program), pointed
/// at `core`.
fn provider(core: &Path) -> Provider {
    let decl = declared();
    let name = decl["name"].as_str().unwrap().to_owned();
    let args: Vec<String> = decl["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_owned())
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Provider::new(&name, decl["command"].as_str().unwrap(), &args, expect(&name))
        .with_var("GEMINI_DIRECT_DIR", core.to_str().unwrap())
}

/// The environment of the adapter on the fake core, or `None` (with a message) when `node` is missing.
fn provider_env() -> Option<Env> {
    if node_missing() {
        return None;
    }
    Some(Env::new(provider(&fake_core())))
}

#[test]
fn text_prompt_is_echoed() {
    let Some(env) = provider_env() else { return };
    env.approve();
    let (ok, out, err) = env.print("hello there");
    assert!(ok, "stdout: {out}\nstderr: {err}");
    assert!(out.contains("echo: hello there"), "stdout: {out}\nstderr: {err}");
}

#[test]
fn reasoning_block_reaches_the_agent() {
    let Some(env) = provider_env() else { return };
    env.approve();
    let mut rpc = env.rpc(&["--thinking", "high"]);
    rpc.run("hi");
    let thinking: String = rpc
        .seen
        .iter()
        .filter(|v| v["type"] == "message_update" && v["assistantMessageEvent"]["type"] == "thinking_delta")
        .map(|v| v["assistantMessageEvent"]["delta"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(thinking, "thinking about: hi", "seen: {:#?}", rpc.seen);
    assert!(rpc.text_since(0).contains("echo: hi"));
}

#[test]
fn tool_call_round_trip() {
    let Some(env) = provider_env() else { return };
    env.approve();
    std::fs::write(env.cwd().join("marker-file.txt"), "x").unwrap();
    let mut rpc = env.rpc(&["--tools", "bash"]);
    rpc.run(&env.expect().tool_prompt.clone());
    let result = rpc
        .seen
        .iter()
        .find(|v| v["type"] == "tool_execution_end")
        .unwrap_or_else(|| panic!("no tool_execution_end; seen: {:#?}", rpc.seen));
    assert_eq!(result["toolName"], "bash");
    assert_ne!(result["isError"], true, "{result}");
    assert!(result.to_string().contains("marker-file.txt"), "{result}");
    let text = rpc.text_since(0);
    assert!(text.starts_with("tool result:"), "text: {text}");
    assert!(text.contains("marker-file.txt"), "text: {text}");
    let log = std::fs::read_to_string(env.provider_log()).unwrap();
    assert_eq!(log.lines().filter(|l| l.starts_with("stream ")).count(), 2, "{log}");
}

#[test]
fn error_ends_the_run_with_its_message() {
    let Some(env) = provider_env() else { return };
    env.approve();
    let (ok, out, err) = env.print("fail");
    assert!(!ok, "stdout: {out}\nstderr: {err}");
    assert!(
        format!("{out}{err}").contains("fake failure"),
        "stdout: {out}\nstderr: {err}"
    );
}

#[test]
fn cancel_mid_stream_stops_the_core_work() {
    let Some(env) = provider_env() else { return };
    env.approve();
    let mut rpc = env.rpc(&[]);
    rpc.send(&json!({"type": "prompt", "message": "slow"}));
    rpc.until("the first text_delta", |v| {
        v["type"] == "message_update" && v["assistantMessageEvent"]["type"] == "text_delta"
    });
    let started = Instant::now();
    rpc.send(&json!({"type": "abort"}));
    let settled = rpc.settled();
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "abort took {:?}",
        started.elapsed()
    );
    assert_eq!(settled["aborted"], true, "{settled}");
    let deadline = Instant::now() + WAIT;
    loop {
        let log = std::fs::read_to_string(env.provider_log()).unwrap_or_default();
        if log.lines().any(|l| l.starts_with("cancel ")) {
            break;
        }
        assert!(Instant::now() < deadline, "no cancel line in the core log: {log}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn crashed_adapter_is_restarted() {
    let Some(env) = provider_env() else { return };
    env.approve();
    let mut rpc = env.rpc(&[]);
    rpc.run("crash");
    let ended = rpc
        .seen
        .iter()
        .rfind(|v| v["type"] == "agent_end")
        .unwrap_or_else(|| panic!("no agent_end; seen: {:#?}", rpc.seen))
        .to_string();
    assert!(ended.contains("error"), "{ended}");
    let from = rpc.seen.len();
    rpc.run("hi");
    assert!(
        rpc.text_since(from).contains("echo: hi"),
        "seen: {:#?}",
        &rpc.seen[from..]
    );
}

#[test]
fn model_list_comes_from_the_core_before_sign_in() {
    let Some(env) = provider_env() else { return };
    env.approve();
    let mut rpc = env.rpc(&[]);
    rpc.send(&json!({"type": "get_available_models", "id": "m1"}));
    let reply = rpc.until("the model list", |v| v["type"] == "response" && v["id"] == "m1");
    let models = reply["data"]["models"].as_array().unwrap_or_else(|| panic!("{reply}"));
    for id in &env.expect().model_ids {
        let m = models
            .iter()
            .find(|m| m["provider"] == env.provider.name.as_str() && m["id"] == id.as_str())
            .unwrap_or_else(|| panic!("{}/{id} missing: {reply}", env.provider.name));
        assert_eq!(m["api"], "external", "{m}");
    }
}

/// Talks to the adapter directly over its stdio, as the engine does.
struct Wire {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    rx: std::sync::mpsc::Receiver<Value>,
}

impl Wire {
    fn start(core: &Path) -> Self {
        use std::io::BufRead;
        let mut child = Command::new("node")
            .arg(adapter())
            .env("GEMINI_DIRECT_DIR", core)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let lines = std::io::BufReader::new(stdout).lines().map_while(Result::ok);
            let values = lines.filter_map(|l| serde_json::from_str::<Value>(&l).ok());
            values.take_while(|v| tx.send(v.clone()).is_ok()).for_each(drop);
        });
        let stdin = child.stdin.take();
        Self { child, stdin, rx }
    }

    fn send(&mut self, v: &Value) {
        use std::io::Write;
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    }

    fn until(&self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let v = self
                .rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| panic!("{e} waiting for {what}"));
            if pred(&v) {
                return v;
            }
        }
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

#[test]
fn login_reports_progress_and_signs_in() {
    if node_missing() {
        return;
    }
    let mut wire = Wire::start(&fake_core());
    wire.send(&json!({"type": "hello", "id": "h", "protocol": 1}));
    let hello = wire.until("hello", |v| v["id"] == "h");
    assert_eq!(hello["success"], true, "{hello}");
    assert_eq!(hello["data"]["protocol"], 1, "{hello}");
    assert_eq!(hello["data"]["capabilities"]["login"], true, "{hello}");
    wire.send(&json!({"type": "login", "id": "l1"}));
    let note = wire.until("progress", |v| v["type"] == "extension_ui_request");
    assert_eq!(note["method"], "notify", "{note}");
    assert!(note["message"].as_str().unwrap().contains("sign-in"), "{note}");
    let done = wire.until("login_done", |v| v["type"] == "login_done");
    assert_eq!(done["id"], "l1");
    assert_eq!(done["ok"], true, "{done}");
}

#[test]
fn without_the_core_nothing_is_registered() {
    if node_missing() {
        return;
    }
    let empty = tempfile::tempdir().unwrap();
    let env = Env::new(provider(empty.path()));
    env.approve();
    // The adapter itself answers hello with an error and exits 0.
    let mut wire = Wire::start(empty.path());
    wire.send(&json!({"type": "hello", "id": "h", "protocol": 1}));
    let hello = wire.until("hello", |v| v["id"] == "h");
    assert_eq!(hello["success"], false, "{hello}");
    assert!(wire.child.wait().unwrap().success());
    // And the engine registers no model of it: the model is unknown, and the log says why.
    let (ok, out, err) = env.print("hi");
    assert!(!ok && !out.contains("echo: hi"), "stdout: {out}\nstderr: {err}");
    let log = std::fs::read_to_string(env.agent().join("spidair.log")).unwrap_or_default();
    // The engine's own line: the child's stderr line is written by a reader thread and may miss a short run.
    assert!(
        log.contains(&format!("external provider {}", env.provider.name)) && log.contains("core not found"),
        "log: {log}"
    );
}

#[test]
fn declare_prints_the_declaration_with_the_core() {
    if node_missing() {
        return;
    }
    let decl = declared();
    assert_eq!(decl["command"], "node");
    let args = decl["args"].as_array().unwrap();
    assert_eq!(
        args.last().unwrap().as_str().unwrap(),
        adapter().to_str().unwrap(),
        "{decl}"
    );
    assert!(Path::new(args.last().unwrap().as_str().unwrap()).is_absolute());
    let ids: Vec<&str> = decl["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["echo", "echo-vision"], "{decl}");
}

#[test]
fn declare_prints_nothing_without_the_core() {
    if node_missing() {
        return;
    }
    let (empty, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (code, out, err) = run_adapter("--declare", empty.path(), home.path());
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, "", "{err}");
}

#[test]
fn install_writes_is_idempotent_and_refuses_a_different_file() {
    if node_missing() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let name = declared()["name"].as_str().unwrap().to_owned();
    let file = home
        .path()
        .join(".config/spidair/providers.d")
        .join(format!("{name}.json"));
    let (code, _, err) = run_adapter("--install", &fake_core(), home.path());
    assert_eq!(code, Some(0), "{err}");
    let written = std::fs::read_to_string(&file).unwrap();
    let json: Value = serde_json::from_str(&written).unwrap();
    assert_eq!(json, declared());
    // Same content: a no-op.
    let (code, _, err) = run_adapter("--install", &fake_core(), home.path());
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), written);
    // A different file: refused, untouched.
    std::fs::write(&file, r#"{"name":"mine"}"#).unwrap();
    let (code, _, err) = run_adapter("--install", &fake_core(), home.path());
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("not overwritten"), "{err}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), r#"{"name":"mine"}"#);
}

/// The script moved from `extensions/` to `engine/adapters/` (#109): a declaration that names the old, gone path gets
/// the new one and keeps what else is in it; one whose old script is still there is left alone.
#[test]
fn install_repairs_a_declaration_that_names_the_old_place() {
    if node_missing() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut old = declared();
    let file = home
        .path()
        .join(".config/spidair/providers.d")
        .join(format!("{}.json", old["name"].as_str().unwrap()));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let gone = home.path().join("checkout/extensions/gemini-direct/engine-adapter.mjs");
    *old["args"].as_array_mut().unwrap().last_mut().unwrap() = json!(gone);
    old["env"] = json!({ "KEPT": "yes" });
    std::fs::write(&file, old.to_string()).unwrap();
    let (code, out, err) = run_adapter("--install", &fake_core(), home.path());
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("updated the adapter path"), "{out}");
    let now: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let mut want = declared();
    want["env"] = json!({ "KEPT": "yes" });
    assert_eq!(now, want);
    // The old script still exists (an older checkout): not touched.
    std::fs::create_dir_all(gone.parent().unwrap()).unwrap();
    std::fs::write(&gone, "").unwrap();
    std::fs::write(&file, old.to_string()).unwrap();
    let (code, _, err) = run_adapter("--install", &fake_core(), home.path());
    assert_eq!(code, Some(2), "{err}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), old.to_string());
}

#[test]
fn install_without_the_core_writes_nothing() {
    if node_missing() {
        return;
    }
    let (empty, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (code, _, err) = run_adapter("--install", empty.path(), home.path());
    assert_eq!(code, Some(0), "{err}");
    assert!(!home.path().join(".config").exists());
}
