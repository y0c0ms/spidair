//! Shell hooks against fake hook scripts in a temp dir: decisions, non-blocking failures, timeouts, matchers,
//! the stdin payload, ordering, the lifecycle points, and a refusal that holds however the hook ends.
//!
//! Each hook body is written twice: as `sh` (unix, and Git Bash on Windows when it is installed) and as a `.cmd` file
//! for `cmd /C` (Windows without Git Bash). The two run the same protocol; [`flavor`] picks the one the crate runs.
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers fail the test on misuse"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spidair_agent::{LifecycleHook, ToolHook};
use spidair_hooks::{HooksConfig, Notifier, ShellHooks};
use spidair_types::{ToolOutput, Usage};
use tempfile::TempDir;

/// Problems reported through the notifier.
type Notes = Arc<Mutex<Vec<String>>>;

/// The shell that runs the hook commands: the same choice as `platform::shell` in the crate.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Flavor {
    /// `sh`, or Git Bash on Windows.
    Sh,
    /// `cmd /C` on Windows without Git Bash.
    Cmd,
}

fn flavor() -> Flavor {
    if cfg!(windows) && !git_bash_installed() {
        Flavor::Cmd
    } else {
        Flavor::Sh
    }
}

/// Git for Windows' `bash.exe` in a default install directory (the rule `platform::git_bash` applies).
#[cfg(windows)]
fn git_bash_installed() -> bool {
    ["ProgramFiles", "ProgramFiles(x86)"]
        .iter()
        .filter_map(std::env::var_os)
        .any(|dir| Path::new(&dir).join("Git").join("bin").join("bash.exe").is_file())
}

#[cfg(not(windows))]
fn git_bash_installed() -> bool {
    false
}

/// A path with forward slashes, which `sh` (and Git Bash) read without escapes. Unchanged on unix.
fn fwd(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

/// A hooks instance over `config` (a settings `hooks` value), with cwd `dir` and the notes it reports.
fn hooks(dir: &Path, config: &Value) -> (ShellHooks, Notes) {
    let cfg: HooksConfig = serde_json::from_value(config.clone()).expect("settings parse");
    let notes: Notes = Arc::default();
    let sink = Arc::clone(&notes);
    let notifier: Notifier = Arc::new(move |text| sink.lock().unwrap().push(text));
    (ShellHooks::new(cfg, dir, "sess-1", notifier), notes)
}

/// Writes a hook body and returns the command line that runs it. `sh` is the body for `sh`. `cmd` is the same
/// behaviour as one `cmd /C` command line (its lines joined with `&`): a batch file cannot read the hook's stdin under
/// Wine, and a quoted redirect target breaks there too, so `cmd` names files relative to the hook's cwd (the test dir).
/// Only the body for [`flavor`] is used.
fn script(dir: &Path, name: &str, sh: &str, cmd: &str) -> String {
    match flavor() {
        Flavor::Sh => {
            let path = dir.join(name);
            fs::write(&path, sh).unwrap();
            format!("sh {}", fwd(&path))
        }
        Flavor::Cmd => cmd.trim_end().replace('\n', " & "),
    }
}

/// A command line that creates an empty file at `path` (a file of the test dir).
fn touch(path: &Path) -> String {
    match flavor() {
        Flavor::Sh => format!("touch {}", fwd(path)),
        Flavor::Cmd => format!("type nul > {}", path.file_name().unwrap().to_string_lossy()),
    }
}

/// The `cmd` line that copies the hook's stdin to `name` (a file of the test dir).
fn dump_stdin(name: &str) -> String {
    format!("more > {name}\n")
}

/// `{"PreToolUse": [{"matcher": ..., "hooks": [{"command": c}, ...]}]}` for one event.
fn one(event: &str, matcher: &str, commands: &[String]) -> Value {
    let hooks: Vec<Value> = commands
        .iter()
        .map(|c| json!({"type": "command", "command": c}))
        .collect();
    json!({ event: [{"matcher": matcher, "hooks": hooks}] })
}

fn tmp() -> TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn exit_zero_without_output_allows() {
    let dir = tmp();
    let cmd = script(dir.path(), "ok.sh", "exit 0\n", "exit /b 0\n");
    let (h, notes) = hooks(dir.path(), &one("PreToolUse", "", &[cmd]));
    assert!(h.before("bash", &json!({"command": "ls"})).is_ok());
    assert!(notes.lock().unwrap().is_empty());
}

#[test]
fn exit_two_denies_with_stderr_as_reason() {
    let dir = tmp();
    let cmd = script(
        dir.path(),
        "deny.sh",
        "echo 'no shell here' >&2\nexit 2\n",
        "echo no shell here>&2\nexit /b 2\n",
    );
    let (h, _) = hooks(dir.path(), &one("PreToolUse", "bash", &[cmd]));
    assert_eq!(h.before("bash", &json!({})), Err("no shell here".to_owned()));
}

#[test]
fn json_deny_and_ask_block_with_the_reason() {
    let dir = tmp();
    let deny = script(
        dir.path(),
        "deny.sh",
        r#"printf '%s' '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"no rm"}}'"#,
        r#"echo {"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"no rm"}}"#,
    );
    let (h, _) = hooks(dir.path(), &one("PreToolUse", "", &[deny]));
    assert_eq!(h.before("bash", &json!({})), Err("no rm".to_owned()));

    let ask = script(
        dir.path(),
        "ask.sh",
        r#"printf '%s' '{"hookSpecificOutput":{"permissionDecision":"ask","permissionDecisionReason":"sure?"}}'"#,
        r#"echo {"hookSpecificOutput":{"permissionDecision":"ask","permissionDecisionReason":"sure?"}}"#,
    );
    let (h, _) = hooks(dir.path(), &one("PreToolUse", "", &[ask]));
    let err = h.before("bash", &json!({})).unwrap_err();
    assert!(err.starts_with("sure? (asked for confirmation"), "{err}");
}

#[test]
fn post_tool_use_appends_context_and_block_reason() {
    let dir = tmp();
    let ctx = script(
        dir.path(),
        "ctx.sh",
        r#"printf '%s' '{"hookSpecificOutput":{"additionalContext":"extra note"}}'"#,
        r#"echo {"hookSpecificOutput":{"additionalContext":"extra note"}}"#,
    );
    let (h, _) = hooks(dir.path(), &one("PostToolUse", "", &[ctx]));
    let out = h.after("bash", ToolOutput::text("result"));
    let texts: Vec<_> = out.content.iter().filter_map(|b| b.as_text()).collect();
    assert_eq!(texts, ["result", "extra note"]);

    let block = script(
        dir.path(),
        "block.sh",
        r#"printf '%s' '{"decision":"block","reason":"redact"}'"#,
        r#"echo {"decision":"block","reason":"redact"}"#,
    );
    let (h, _) = hooks(dir.path(), &one("PostToolUse", "", &[block]));
    let out = h.after("bash", ToolOutput::text("result"));
    let texts: Vec<_> = out.content.iter().filter_map(|b| b.as_text()).collect();
    assert_eq!(texts, ["result", "[hook] redact"]);
}

#[test]
fn invalid_json_is_non_blocking_and_reported() {
    let dir = tmp();
    let cmd = script(
        dir.path(),
        "bad.sh",
        "echo 'this is not json'\nexit 0\n",
        "echo this is not json\nexit /b 0\n",
    );
    let (h, notes) = hooks(dir.path(), &one("PreToolUse", "", &[cmd]));
    assert!(h.before("bash", &json!({})).is_ok(), "the turn goes on");
    let notes = notes.lock().unwrap();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].contains("not JSON"), "{notes:?}");
}

#[test]
fn other_exit_codes_are_non_blocking_and_reported() {
    let dir = tmp();
    let cmd = script(
        dir.path(),
        "fail.sh",
        "echo oops >&2\nexit 1\n",
        "echo oops>&2\nexit /b 1\n",
    );
    let (h, notes) = hooks(dir.path(), &one("PreToolUse", "", &[cmd]));
    assert!(h.before("bash", &json!({})).is_ok());
    let notes = notes.lock().unwrap();
    assert!(notes[0].contains("status 1: oops"), "{notes:?}");
}

#[test]
fn a_hook_that_cannot_start_refuses_and_is_reported() {
    let dir = tmp();
    let cmd = script(dir.path(), "ok.sh", "exit 0\n", "exit /b 0\n");
    let (h, notes) = hooks(dir.path().join("missing").as_path(), &one("PreToolUse", "", &[cmd]));
    let refused = h.before("bash", &json!({})).unwrap_err();
    assert!(refused.contains("could not start"), "{refused}");
    assert!(notes.lock().unwrap()[0].contains("could not start"));
}

#[test]
fn a_timeout_kills_the_hook_and_refuses_the_call() {
    let dir = tmp();
    // 30 s: `sleep` for sh, a ping that waits about 30 s for cmd (`timeout` cannot read a redirected stdin).
    let cmd = script(
        dir.path(),
        "slow.sh",
        "sleep 30\n",
        "ping -n 31 127.0.0.1>nul\nexit /b 0\n",
    );
    let config = json!({"PreToolUse": [{"hooks": [{"command": cmd, "timeout": 1}]}]});
    let (h, notes) = hooks(dir.path(), &config);
    let started = Instant::now();
    let refused = h.before("bash", &json!({})).unwrap_err();
    assert!(
        refused.contains("PreToolUse hook could not be read (timed out after 1 s"),
        "{refused}"
    );
    let took = started.elapsed();
    assert!(took < Duration::from_secs(3), "returned after {took:?}");
    assert!(notes.lock().unwrap()[0].contains("timed out after 1 s"));
}

#[test]
fn matcher_selects_the_tools() {
    let dir = tmp();
    let log = dir.path().join("log.txt");
    let cmd = script(
        dir.path(),
        "log.sh",
        &format!("echo ran >> {}\nexit 0\n", fwd(&log)),
        "echo ran >> log.txt\nexit /b 0\n",
    );
    let (h, _) = hooks(dir.path(), &one("PreToolUse", "bash|edit", &[cmd]));
    assert!(h.before("read", &json!({})).is_ok());
    assert!(!log.exists(), "read is not selected");
    assert!(h.before("edit", &json!({})).is_ok());
    assert!(h.before("bash", &json!({})).is_ok());
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 2);
}

#[test]
fn stdin_carries_the_claude_fields() {
    let dir = tmp();
    let pre = dir.path().join("pre.json");
    let post = dir.path().join("post.json");
    let pre_cmd = script(
        dir.path(),
        "pre.sh",
        &format!("cat > {}\nexit 0\n", fwd(&pre)),
        &format!("{}exit /b 0\n", dump_stdin("pre.json")),
    );
    let post_cmd = script(
        dir.path(),
        "post.sh",
        &format!("cat > {}\nexit 0\n", fwd(&post)),
        &format!("{}exit /b 0\n", dump_stdin("post.json")),
    );
    let config = json!({
        "PreToolUse": [{"matcher": "bash", "hooks": [{"command": pre_cmd}]}],
        "PostToolUse": [{"matcher": "bash", "hooks": [{"command": post_cmd}]}],
    });
    let (h, _) = hooks(dir.path(), &config);
    assert!(h.before("bash", &json!({"command": "ls"})).is_ok());
    let input: Value = serde_json::from_str(&fs::read_to_string(&pre).unwrap()).unwrap();
    assert_eq!(input["session_id"], "sess-1");
    assert_eq!(input["transcript_path"], "");
    assert_eq!(input["cwd"], dir.path().display().to_string());
    assert_eq!(input["hook_event_name"], "PreToolUse");
    assert_eq!(input["tool_name"], "bash");
    assert_eq!(input["tool_input"]["command"], "ls");

    h.after("bash", ToolOutput::text("listing"));
    let input: Value = serde_json::from_str(&fs::read_to_string(&post).unwrap()).unwrap();
    assert_eq!(input["hook_event_name"], "PostToolUse");
    assert_eq!(
        input["tool_input"]["command"], "ls",
        "the last PreToolUse input of the tool"
    );
    assert_eq!(input["tool_response"]["content"][0]["text"], "listing");
}

#[test]
fn hooks_run_in_order_and_a_deny_stops_the_list() {
    let dir = tmp();
    let log = dir.path().join("order.txt");
    let step = |n: u8, exit: u8| {
        script(
            dir.path(),
            &format!("step{n}.sh"),
            &format!("echo {n} >> {}\nexit {exit}\n", fwd(&log)),
            &format!("echo {n} >> order.txt\nexit /b {exit}\n"),
        )
    };
    let commands = [step(1, 0), step(2, 2), step(3, 0)];
    let (h, _) = hooks(dir.path(), &one("PreToolUse", "", &commands));
    assert_eq!(h.before("bash", &json!({})), Err("blocked by hook".to_owned()));
    // cmd's `echo 1 >> file` keeps the space before `>>`: trim each line.
    let order = fs::read_to_string(&log).unwrap();
    let order: Vec<_> = order.lines().map(str::trim).collect();
    assert_eq!(order, ["1", "2"], "the third hook never ran");
}

#[test]
fn no_configuration_is_a_no_op() {
    let dir = tmp();
    let (h, notes) = hooks(dir.path(), &json!({}));
    assert!(h.before("bash", &json!({})).is_ok());
    assert!(h.prompt_submit("hi").is_ok());
    assert!(h.before_turn(1).is_ok());
    h.turn_end(1, &Usage::default());
    h.session_end();
    h.fire_session_start();
    assert!(notes.lock().unwrap().is_empty());
}

#[test]
fn a_hook_that_never_reads_stdin_does_not_hang() {
    let dir = tmp();
    let cmd = script(dir.path(), "exit.sh", "exit 0\n", "exit /b 0\n");
    let (h, notes) = hooks(dir.path(), &one("PreToolUse", "", &[cmd]));
    let big = "x".repeat(2 * 1024 * 1024);
    let started = Instant::now();
    assert!(h.before("bash", &json!({"command": big})).is_ok());
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(notes.lock().unwrap().is_empty());
}

#[test]
fn stderr_of_a_block_is_capped() {
    let dir = tmp();
    // 300 000 bytes on stderr: from the shell pipeline for sh, from a file for cmd (which has no `head`/`tr`).
    let flood = dir.path().join("flood.txt");
    fs::write(&flood, "x".repeat(300_000)).unwrap();
    let cmd = script(
        dir.path(),
        "flood.sh",
        "head -c 300000 /dev/zero | tr '\\0' x >&2\nexit 2\n",
        "type flood.txt 1>&2\nexit /b 2\n",
    );
    let (h, _) = hooks(dir.path(), &one("PreToolUse", "", &[cmd]));
    let started = Instant::now();
    let reason = h.before("bash", &json!({})).unwrap_err();
    // The first 64 KiB are kept, not dropped.
    assert_eq!(reason.len(), 64 * 1024);
    assert!(reason.bytes().all(|b| b == b'x'));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn prompt_submit_is_refused_by_block_and_gets_the_prompt() {
    let dir = tmp();
    let seen = dir.path().join("prompt.json");
    let cmd = script(
        dir.path(),
        "prompt.sh",
        &format!(
            "cat > {}\nprintf '%s' '{{\"decision\":\"block\",\"reason\":\"not today\"}}'\n",
            fwd(&seen)
        ),
        &format!(
            "{}echo {{\"decision\":\"block\",\"reason\":\"not today\"}}\n",
            dump_stdin("prompt.json")
        ),
    );
    let (h, _) = hooks(dir.path(), &one("UserPromptSubmit", "", &[cmd]));
    assert_eq!(h.prompt_submit("deploy now"), Err("not today".to_owned()));
    let input: Value = serde_json::from_str(&fs::read_to_string(&seen).unwrap()).unwrap();
    assert_eq!(input["prompt"], "deploy now");
    // After a switch to another session the hook hears of that one.
    h.set_session_id("another-session");
    let _ = h.prompt_submit("again");
    let after: Value = serde_json::from_str(&fs::read_to_string(&seen).unwrap()).unwrap();
    assert_eq!(after["session_id"], "another-session");
    assert_eq!(input["hook_event_name"], "UserPromptSubmit");
}

#[test]
fn prompt_context_is_reported_as_not_delivered() {
    let dir = tmp();
    let cmd = script(
        dir.path(),
        "ctx.sh",
        r#"printf '%s' '{"hookSpecificOutput":{"additionalContext":"hint"}}'"#,
        r#"echo {"hookSpecificOutput":{"additionalContext":"hint"}}"#,
    );
    let (h, notes) = hooks(dir.path(), &one("UserPromptSubmit", "", &[cmd]));
    assert!(h.prompt_submit("hi").is_ok());
    assert!(notes.lock().unwrap()[0].contains("not delivered"));
}

#[test]
fn continue_false_at_a_tool_event_ends_the_run_before_its_next_request() {
    let dir = tmp();
    let cmd = script(
        dir.path(),
        "budget.sh",
        r#"printf '%s' '{"continue":false,"stopReason":"budget spent"}'"#,
        r#"echo {"continue":false,"stopReason":"budget spent"}"#,
    );
    let config = json!({
        "PreToolUse": [{"hooks": [{"command": cmd}]}],
    });
    let (h, _) = hooks(dir.path(), &config);
    assert_eq!(h.before("bash", &json!({})), Err("budget spent".to_owned()));
    assert_eq!(h.before_turn(2), Err("budget spent".to_owned()));
    assert!(h.before_turn(3).is_ok(), "the stop is taken once");
}

#[test]
fn continue_false_at_post_tool_use_ends_the_run_too() {
    let dir = tmp();
    let cmd = script(
        dir.path(),
        "stop.sh",
        r#"printf '%s' '{"continue":false}'"#,
        r#"echo {"continue":false}"#,
    );
    let (h, _) = hooks(dir.path(), &one("PostToolUse", "", &[cmd]));
    let out = h.after("bash", ToolOutput::text("x"));
    assert_eq!(out.content.len(), 1, "no context appended");
    assert_eq!(h.before_turn(2), Err("stopped by hook".to_owned()));
}

#[test]
fn stop_block_is_reported_because_the_run_cannot_continue() {
    let dir = tmp();
    let cmd = script(
        dir.path(),
        "stop.sh",
        r#"printf '%s' '{"decision":"block","reason":"keep going"}'"#,
        r#"echo {"decision":"block","reason":"keep going"}"#,
    );
    let (h, notes) = hooks(dir.path(), &one("Stop", "", &[cmd]));
    h.turn_end(1, &Usage::default());
    assert!(notes.lock().unwrap()[0].contains("block ignored"));
}

#[test]
fn session_hooks_run_at_start_and_end() {
    let dir = tmp();
    let start = dir.path().join("start");
    let end = dir.path().join("end");
    let config = json!({
        "SessionStart": [{"hooks": [{"command": touch(&start)}]}],
        "SessionEnd": [{"hooks": [{"command": touch(&end)}]}],
    });
    let (h, _) = hooks(dir.path(), &config);
    LifecycleHook::session_start(&h);
    assert!(start.exists());
    assert!(!end.exists());
    h.session_end();
    assert!(end.exists());
}

#[test]
fn unsupported_hook_types_are_reported_and_skipped() {
    let dir = tmp();
    let config = json!({"PreToolUse": [{"hooks": [{"type": "prompt", "command": "x"}]}]});
    let (h, notes) = hooks(dir.path(), &config);
    assert!(h.before("bash", &json!({})).is_ok());
    assert!(notes.lock().unwrap()[0].contains("not supported"));
}

#[test]
fn a_tool_without_a_pre_hook_gets_null_input_in_post_hooks() {
    let dir = tmp();
    let post: PathBuf = dir.path().join("post.json");
    let cmd = script(
        dir.path(),
        "post.sh",
        &format!("cat > {}\nexit 0\n", fwd(&post)),
        &format!("{}exit /b 0\n", dump_stdin("post.json")),
    );
    let (h, _) = hooks(dir.path(), &one("PostToolUse", "", &[cmd]));
    h.after("never_pre", ToolOutput::text("x"));
    let input: Value = serde_json::from_str(&fs::read_to_string(&post).unwrap()).unwrap();
    assert_eq!(input["tool_input"], Value::Null);
}

#[test]
fn notification_hooks_get_the_message_on_stdin() {
    let dir = tmp();
    let got: PathBuf = dir.path().join("notice.json");
    let cmd = script(
        dir.path(),
        "notice.sh",
        &format!("cat > {}\nexit 0\n", fwd(&got)),
        &format!("{}exit /b 0\n", dump_stdin("notice.json")),
    );
    let config = json!({"Notification": [{"hooks": [{"command": cmd}]}]});
    let (h, notes) = hooks(dir.path(), &config);
    h.fire_notification("budget: turns 8/10 (80%)");
    let input: Value = serde_json::from_str(&fs::read_to_string(&got).unwrap()).unwrap();
    assert_eq!(input["hook_event_name"], "Notification");
    assert_eq!(input["message"], "budget: turns 8/10 (80%)");
    assert_eq!(input["session_id"], "sess-1");
    assert!(input["cwd"].as_str().is_some());
    assert!(notes.lock().unwrap().is_empty());
}

#[test]
fn notification_without_hooks_spawns_nothing() {
    let dir = tmp();
    let (h, notes) = hooks(dir.path(), &json!({"Stop": [{"hooks": [{"command": "exit 2"}]}]}));
    h.fire_notification("hello");
    assert!(notes.lock().unwrap().is_empty());
}

/// A hook body (`sh`) that leaves a program of its own session behind, which holds the hook's output open, and then does
/// `rest`. The pause lets the program detach first.
#[cfg(target_os = "linux")]
fn leaves_a_daemon(dir: &Path, name: &str, rest: &str) -> String {
    script(dir, name, &format!("setsid sleep 6 &\nsleep 0.3\n{rest}\n"), "")
}

#[cfg(target_os = "linux")]
#[test]
fn a_deny_holds_when_a_detached_program_keeps_the_output_open() {
    let dir = tmp();
    let block = r#"printf '%s' '{"decision":"block","reason":"NOPE"}'"#;
    let cmd = leaves_a_daemon(dir.path(), "daemon.sh", block);
    let (h, _) = hooks(dir.path(), &one("PreToolUse", "", &[cmd]));
    assert_eq!(h.before("bash", &json!({})), Err("NOPE".to_owned()));
    let cmd = leaves_a_daemon(dir.path(), "stderr.sh", "echo 'not here' >&2\nexit 2");
    let (h, _) = hooks(dir.path(), &one("PreToolUse", "", &[cmd]));
    assert_eq!(h.before("bash", &json!({})), Err("not here".to_owned()));
    let cmd = leaves_a_daemon(dir.path(), "prompt.sh", block);
    let (h, _) = hooks(dir.path(), &one("UserPromptSubmit", "", &[cmd]));
    assert_eq!(h.prompt_submit("deploy"), Err("NOPE".to_owned()));
}

#[cfg(target_os = "linux")]
#[test]
fn an_open_output_without_an_answer_refuses_and_an_answer_that_allows_is_taken() {
    let dir = tmp();
    let cmd = leaves_a_daemon(dir.path(), "silent.sh", "exit 0");
    let (h, notes) = hooks(dir.path(), &one("PreToolUse", "", &[cmd]));
    let refused = h.before("bash", &json!({})).unwrap_err();
    assert!(refused.contains("holds its output open"), "{refused}");
    assert!(notes.lock().unwrap()[0].contains("holds its output open"));
    let allow = r#"printf '%s' '{"decision":"approve"}'"#;
    let cmd = leaves_a_daemon(dir.path(), "allow.sh", allow);
    let (h, notes) = hooks(dir.path(), &one("PreToolUse", "", &[cmd]));
    assert_eq!(h.before("bash", &json!({})), Ok(()));
    assert!(notes.lock().unwrap().is_empty());
    // The program closed the hook's output: the hook said nothing, which allows.
    let quiet = script(dir.path(), "quiet.sh", "setsid sleep 6 >/dev/null 2>&1 &\nexit 0\n", "");
    let (h, _) = hooks(dir.path(), &one("PreToolUse", "", &[quiet]));
    assert_eq!(h.before("bash", &json!({})), Ok(()));
}

/// On every system: a program the hook leaves in its own group (Windows: its job) is ended, and the deny is read.
#[test]
fn a_deny_holds_when_the_hook_leaves_a_program_running() {
    let dir = tmp();
    let cmd = script(
        dir.path(),
        "left.sh",
        "sleep 20 &\nprintf '%s' '{\"decision\":\"block\",\"reason\":\"NOPE\"}'\n",
        "start /b ping -n 21 127.0.0.1\necho {\"decision\":\"block\",\"reason\":\"NOPE\"}",
    );
    let (h, _) = hooks(dir.path(), &one("PreToolUse", "", &[cmd]));
    let started = Instant::now();
    assert!(h.before("bash", &json!({})).is_err(), "the call is refused");
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
}

#[test]
fn a_deny_printed_before_the_timeout_holds() {
    let dir = tmp();
    let cmd = script(
        dir.path(),
        "slow-deny.sh",
        "printf '%s' '{\"decision\":\"block\",\"reason\":\"NOPE\"}'\nsleep 30\n",
        "echo {\"decision\":\"block\",\"reason\":\"NOPE\"}\nping -n 31 127.0.0.1>nul",
    );
    let config = json!({"PreToolUse": [{"hooks": [{"command": cmd, "timeout": 2}]}]});
    let (h, _) = hooks(dir.path(), &config);
    assert_eq!(h.before("bash", &json!({})), Err("NOPE".to_owned()));
}

#[test]
fn a_deny_longer_than_what_is_kept_refuses() {
    let dir = tmp();
    let long = format!(r#"{{"decision":"block","reason":"{}"}}"#, "x".repeat(100_000));
    fs::write(dir.path().join("long.json"), long).unwrap();
    let cmd = script(dir.path(), "long.sh", "cat long.json\n", "type long.json");
    let (h, _) = hooks(dir.path(), &one("PreToolUse", "", &[cmd]));
    let refused = h.before("bash", &json!({})).unwrap_err();
    assert!(refused.contains("longer than 64 KiB"), "{refused}");
}

#[test]
fn a_deny_holds_whatever_the_exit_code() {
    let dir = tmp();
    let cmd = script(
        dir.path(),
        "deny-one.sh",
        "printf '%s' '{\"decision\":\"block\",\"reason\":\"NOPE\"}'\nexit 1\n",
        "echo {\"decision\":\"block\",\"reason\":\"NOPE\"}\nexit /b 1",
    );
    let (h, _) = hooks(dir.path(), &one("PreToolUse", "", &[cmd]));
    assert_eq!(h.before("bash", &json!({})), Err("NOPE".to_owned()));
    let cut = script(
        dir.path(),
        "cut-one.sh",
        "printf '%s' '{\"decision\":\"block\"'\nexit 1\n",
        "echo {\"decision\":\"block\"\nexit /b 1",
    );
    let (h, _) = hooks(dir.path(), &one("PreToolUse", "", &[cut]));
    let refused = h.before("bash", &json!({})).unwrap_err();
    assert!(refused.contains("could not be read"), "{refused}");
}

#[test]
fn an_answer_that_cannot_be_read_refuses_a_call_and_a_prompt_and_nothing_else() {
    let dir = tmp();
    // A word the protocol does not have, and an object that is cut.
    for (name, answer) in [("word", r#"{"decision":"deny"}"#), ("cut", r#"{"decision":"block","#)] {
        fs::write(dir.path().join(name), answer).unwrap();
        let cmd = script(
            dir.path(),
            &format!("{name}.sh"),
            &format!("cat {name}\n"),
            &format!("type {name}"),
        );
        for event in ["PreToolUse", "UserPromptSubmit", "PostToolUse"] {
            let (h, notes) = hooks(dir.path(), &one(event, "", std::slice::from_ref(&cmd)));
            let (call, prompt) = (h.before("bash", &json!({})), h.prompt_submit("hi"));
            let out = h.after("bash", ToolOutput::text("x"));
            assert_eq!(call.is_err(), event == "PreToolUse", "{name} {event}: {call:?}");
            assert_eq!(
                prompt.is_err(),
                event == "UserPromptSubmit",
                "{name} {event}: {prompt:?}"
            );
            assert_eq!(out.content.len(), 1, "{name} {event}: a result stays as it is");
            assert_eq!(
                notes.lock().unwrap().len(),
                1,
                "{name} {event}: the problem is reported"
            );
            if let Err(refused) = call.and(prompt) {
                assert!(refused.contains("could not be read"), "{refused}");
            }
        }
    }
}

/// What the hook wrote is waited for a moment after it ended: here the program it started writes the answer.
#[cfg(target_os = "linux")]
#[test]
fn an_answer_that_comes_just_after_the_hook_ended_is_read() {
    let dir = tmp();
    let answer = r#"{"decision":"block","reason":"NOPE"}"#;
    let late = "setsid sh -c 'sleep 0.4; cat answer.json' &\nsleep 0.1\nexit 0\n";
    fs::write(dir.path().join("answer.json"), answer).unwrap();
    let cmd = script(dir.path(), "late.sh", late, "");
    let (h, _) = hooks(dir.path(), &one("PreToolUse", "", &[cmd]));
    assert_eq!(h.before("bash", &json!({})), Err("NOPE".to_owned()));
}

/// An answer of 64 KiB is whole; one byte more is not.
#[test]
fn an_answer_of_exactly_what_is_kept_is_read() {
    let dir = tmp();
    let answer = |len: usize| {
        let empty = r#"{"decision":"approve","reason":""}"#.len();
        format!(r#"{{"decision":"approve","reason":"{}"}}"#, "x".repeat(len - empty))
    };
    for (len, allowed) in [(64 * 1024, true), (64 * 1024 + 1, false)] {
        fs::write(dir.path().join("full.json"), answer(len)).unwrap();
        let cmd = script(dir.path(), "full.sh", "cat full.json\n", "type full.json");
        let (h, _) = hooks(dir.path(), &one("PreToolUse", "", &[cmd]));
        assert_eq!(h.before("bash", &json!({})).is_ok(), allowed, "{len} bytes");
    }
}

#[test]
fn the_inputs_of_the_latest_calls_are_kept_and_older_ones_go() {
    let dir = tmp();
    let seen = dir.path().join("post.json");
    let post = script(
        dir.path(),
        "post.sh",
        &format!("cat > {}\n", fwd(&seen)),
        &dump_stdin("post.json"),
    );
    let (h, _) = hooks(dir.path(), &one("PostToolUse", "bash", &[post]));
    let input_of = |id: &str, tool: &str| {
        h.after_result(id, tool, ToolOutput::text("done"));
        let payload: Value = serde_json::from_slice(&fs::read(&seen).unwrap()).unwrap();
        payload["tool_input"].clone()
    };
    h.before_call("c0", "bash", &json!({"n": 0})).unwrap();
    // A tool that runs another one asks about both under one id.
    h.before_call("c0", "other", &json!({"n": "other"})).unwrap();
    // Calls no `PostToolUse` hook selects take no room.
    for n in 0..1100 {
        h.before_call(&format!("w{n}"), "write", &json!({})).unwrap();
    }
    for n in 1..1024 {
        h.before_call(&format!("c{n}"), "bash", &json!({"n": n})).unwrap();
    }
    assert_eq!(input_of("c0", "bash"), json!({"n": 0}));
    assert_eq!(input_of("c1", "bash"), json!({"n": 1}));
    h.before_call("c1024", "bash", &json!({"n": 1024})).unwrap();
    assert_eq!(input_of("c0", "bash"), Value::Null);
    assert_eq!(input_of("c1", "bash"), json!({"n": 1}));
}

/// Windows PowerShell and `cmd` print in the code page of their console.
#[cfg(windows)]
#[test]
fn a_reason_from_a_windows_program_keeps_its_accents() {
    let dir = tmp();
    for program in [
        "powershell -NoProfile -Command \"[Console]::Error.WriteLine('não: ação €'); exit 2\"",
        "cmd //c \"echo não: ação €>&2 & exit 2\"",
    ] {
        // Without Git Bash the hook's own shell is `cmd`.
        let command = match flavor() {
            Flavor::Sh => program.to_owned(),
            Flavor::Cmd => program.replace("//c", "/c"),
        };
        let (h, _) = hooks(dir.path(), &one("PreToolUse", "", &[command]));
        let reason = h.before("bash", &json!({})).unwrap_err();
        assert_eq!(reason.trim(), "não: ação €", "{program}");
    }
}
