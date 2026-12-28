//! External provider programs through the real `spidair` binary, with the fake provider
//! (`engine/tools/fake-external-provider.mjs`, run by `node`): text, reasoning, a tool round trip, an error, a cancel,
//! a crash and restart, the approval rule, the model list and the stop on exit. Each test has its own temp home, agent
//! dir (with the `trust.json` approval) and cwd. They skip with a message when `node` is not on `PATH`.
//!
//! The setup and the run helpers live in `support::external_provider`; what is specific to the fake (its prompts,
//! texts and model ids) is the data of `Provider::fake()`, so another adapter runs these scenarios with its own.

use std::time::{Duration, Instant};

use serde_json::json;

use crate::support::external_provider::{Env, WAIT};

/// The environment of the provider under test, or `None` (with a message) when its command is missing.
fn provider_env() -> Option<Env> {
    let env = Env::fake();
    if env.provider.command_missing() {
        return None;
    }
    Some(env)
}

#[test]
fn text_prompt_is_echoed() {
    let Some(env) = provider_env() else { return };
    env.approve();
    let (ok, out, err) = env.print("hello there");
    assert!(ok, "stdout: {out}\nstderr: {err}");
    assert!(
        out.contains(&format!("{}hello there", env.expect().echo_prefix)),
        "stdout: {out}\nstderr: {err}"
    );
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
    assert_eq!(thinking, env.expect().reasoning_for_hi, "seen: {:#?}", rpc.seen);
    assert!(rpc.text_since(0).contains(&format!("{}hi", env.expect().echo_prefix)));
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
    assert!(text.starts_with(&env.expect().tool_answer_prefix), "text: {text}");
    assert!(text.contains("marker-file.txt"), "text: {text}");
    // The second request carried the tool result.
    let log = std::fs::read_to_string(env.provider_log()).unwrap();
    assert_eq!(
        log.lines()
            .filter(|l| l.starts_with(&env.expect().stream_log_prefix))
            .count(),
        2,
        "{log}"
    );
}

#[test]
fn error_ends_the_run_with_its_message() {
    let Some(env) = provider_env() else { return };
    env.approve();
    let (ok, out, err) = env.print(&env.expect().fail_prompt);
    assert!(!ok, "stdout: {out}\nstderr: {err}");
    assert!(
        format!("{out}{err}").contains(&env.expect().fail_text),
        "stdout: {out}\nstderr: {err}"
    );
}

#[test]
fn cancel_mid_stream_stops_the_provider_work() {
    let Some(env) = provider_env() else { return };
    env.approve();
    let mut rpc = env.rpc(&[]);
    rpc.send(&json!({"type": "prompt", "message": env.expect().slow_prompt}));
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
        if log.lines().any(|l| l.starts_with(&env.expect().cancel_log_prefix)) {
            break;
        }
        assert!(Instant::now() < deadline, "no cancel line in the provider log: {log}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn crashed_provider_is_restarted() {
    let Some(env) = provider_env() else { return };
    env.approve();
    let mut rpc = env.rpc(&[]);
    rpc.run(&env.expect().crash_prompt.clone());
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
        rpc.text_since(from)
            .contains(&format!("{}hi", env.expect().echo_prefix)),
        "seen: {:#?}",
        &rpc.seen[from..]
    );
}

#[test]
fn unapproved_provider_is_not_used() {
    let Some(env) = provider_env() else { return };
    let (ok, out, err) = env.print("hi");
    assert!(!ok, "stdout: {out}\nstderr: {err}");
    assert!(
        !out.contains(&format!("{}hi", env.expect().echo_prefix)),
        "stdout: {out}"
    );
    assert!(
        err.contains("not approved yet") && err.contains("terminal"),
        "stderr should name the approval step: {err}"
    );
    assert!(!env.agent().join("trust.json").exists(), "trust.json must stay absent");
    assert!(!env.provider_log().exists(), "the program must not have started");
}

#[test]
fn project_declaration_is_ignored() {
    let Some(env) = provider_env() else { return };
    // Only a project folder declares the provider, and it would be approved if it were read.
    std::fs::remove_dir_all(env.home().join(".config/spidair/providers.d")).unwrap();
    for dir in [
        env.cwd().join("providers.d"),
        env.cwd().join(".spidair/providers.d"),
        env.cwd().join(".config/spidair/providers.d"),
    ] {
        env.declare(&dir);
    }
    env.approve();
    let (ok, out, err) = env.print("hi");
    assert!(!ok, "stdout: {out}\nstderr: {err}");
    assert!(
        !out.contains(&format!("{}hi", env.expect().echo_prefix)),
        "stdout: {out}"
    );
    assert!(!env.provider_log().exists(), "the program must not have started");
}

#[test]
fn model_list_has_the_fake_models() {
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

#[cfg(unix)]
#[test]
fn provider_process_does_not_outlive_the_engine() {
    let Some(env) = provider_env() else { return };
    env.approve();
    let mut rpc = env.rpc(&[]);
    rpc.run("hi");
    let log = std::fs::read_to_string(env.agent().join("spidair.log")).unwrap();
    let pid: i32 = log
        .lines()
        .find_map(|l| l.split(env.expect().pid_log_marker.as_str()).nth(1))
        .unwrap_or_else(|| panic!("no pid line in spidair.log: {log}"))
        .trim()
        .parse()
        .unwrap();
    assert!(alive(pid), "the fake should run while the engine does");
    assert!(rpc.finish().success());
    let deadline = Instant::now() + Duration::from_secs(30);
    while alive(pid) {
        assert!(
            Instant::now() < deadline,
            "the fake (pid {pid}) is still running after the engine exited"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Whether process `pid` exists and is not a zombie.
#[cfg(unix)]
fn alive(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => !stat.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z'),
        Err(_) => false,
    }
}
