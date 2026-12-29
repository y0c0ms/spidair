//! The bash tool against real processes.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers fail loudly")]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spidair_tools::BashTool;
use spidair_types::{CancelToken, ContentBlock, JobProgress, Tool, ToolContext, ToolOutcome, ToolOutput, ToolUpdates};

fn ctx() -> ToolContext {
    ToolContext {
        cwd: std::env::temp_dir(),
        ..ToolContext::default()
    }
}

async fn run_in(args: Value, ctx: ToolContext) -> ToolOutput {
    match BashTool::default().execute("c".into(), args, ctx).await.unwrap() {
        ToolOutcome::Done(out) => out,
        ToolOutcome::Pending(_) => panic!("expected Done"),
    }
}

async fn run(command: &str) -> ToolOutput {
    run_in(json!({ "command": command }), ctx()).await
}

/// The result of a call. A call that moved to the background (a timeout shorter than the grace does so at once) is
/// settled by its job's result.
async fn settled(args: Value) -> ToolOutput {
    match BashTool::default().execute("c".into(), args, ctx()).await.unwrap() {
        ToolOutcome::Done(out) => out,
        ToolOutcome::Pending(job) => job.result.await.unwrap(),
    }
}

fn text(out: &ToolOutput) -> String {
    match out.content.as_slice() {
        [ContentBlock::Text(t)] => t.text.clone(),
        [] => String::new(),
        other => panic!("unexpected content {other:?}"),
    }
}

/// Waits until process `pid` is gone (killed and reaped).
fn assert_gone(pid: &str) {
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let start = Instant::now();
    while proc.exists() && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!proc.exists(), "process {pid} still runs");
}

/// The pid a command printed on its first output line.
fn first_line(out: &str) -> &str {
    out.lines().next().unwrap().trim()
}

#[test]
fn definition_mirrors_pi() {
    let def = BashTool::default().definition();
    assert_eq!(def.name, "bash");
    assert!(
        def.description
            .starts_with("Execute bash commands (ls, grep, find, etc.) in the current working directory.")
    );
    assert!(def.description.contains("last 2000 lines or 50KB"));
    assert!(def.description.contains("background: true"));
    assert_eq!(def.parameters["required"], json!(["command"]));
    assert_eq!(def.parameters["properties"]["timeout"]["type"], "number");
    assert_eq!(def.parameters["properties"]["background"]["type"], "boolean");
}

#[tokio::test]
async fn exit_codes() {
    let ok = run("true").await;
    assert_eq!(
        (text(&ok).as_str(), ok.is_error, ok.details),
        ("(no output)", false, Some(json!({"exitCode": 0})))
    );
    let fail = run("echo hi; exit 3").await;
    assert!(fail.is_error);
    assert_eq!(text(&fail), "hi\nexit 3 (last command)");
    // Only the last command failed: its stderr follows the kept stdout, one status line, no blank lines, still an error (Pi).
    let last_fails = run("echo kept; ls /nonexistent-w3").await;
    let shown = text(&last_fails);
    assert!(last_fails.is_error);
    assert!(
        shown.starts_with("kept\n") && shown.ends_with("\nexit 2 (last command)"),
        "{shown}"
    );
    assert!(
        !shown.contains("\n\n") && shown.matches("exit ").count() == 1,
        "{shown}"
    );
    let killed = run("kill -9 $$").await;
    assert_eq!(
        text(&killed),
        "(no output; stderr may have been redirected, e.g. 2>/dev/null)\nexit 137 (last command)"
    );
    // Non-zero with empty output names the redirect possibility; the code stays last.
    let redirected = run("ls /nonexistent-w3 2>/dev/null").await;
    assert!(redirected.is_error);
    assert_eq!(
        text(&redirected),
        "(no output; stderr may have been redirected, e.g. 2>/dev/null)\nexit 2 (last command)"
    );
    // Exit 0 with empty output is unchanged, and so is non-zero with output.
    let silent_ok = run("ls /nonexistent-w3 2>/dev/null; true").await;
    assert_eq!((text(&silent_ok).as_str(), silent_ok.is_error), ("(no output)", false));
    let with_output = run("echo err 1>&2; exit 2").await;
    assert_eq!(text(&with_output), "err\nexit 2 (last command)");
    // A pipeline ends with its last command: `head` succeeds, so it is not an error.
    let pipe = run("ls /nonexistent-w3 2>/dev/null | head -1").await;
    assert_eq!((text(&pipe).as_str(), pipe.is_error), ("(no output)", false));
}

#[tokio::test]
async fn stdout_and_stderr_are_merged() {
    let out = run("echo out; sleep 0.05; echo err >&2; sleep 0.05; echo end").await;
    assert_eq!(text(&out), "out\nerr\nend\n");
    assert!(!out.is_error);
}

#[tokio::test]
async fn bad_arguments_and_cwd() {
    let out = run_in(json!({}), ctx()).await;
    assert!(out.is_error && text(&out).starts_with("Invalid arguments"));
    for t in [0.0, -1.0] {
        let out = run_in(json!({"command": "true", "timeout": t}), ctx()).await;
        assert_eq!(text(&out), "Invalid timeout: must be a finite number of seconds");
    }
    let out = run_in(json!({"command": "true", "timeout": 3e9}), ctx()).await;
    assert_eq!(text(&out), "Invalid timeout: maximum is 2147483.647 seconds");

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let here = ToolContext {
        cwd: dir.clone(),
        ..ToolContext::default()
    };
    let out = run_in(json!({"command": "pwd -P"}), here).await;
    assert_eq!(Path::new(text(&out).trim()), dir.canonicalize().unwrap());
    drop(tmp);
    let gone = ToolContext {
        cwd: dir.clone(),
        ..ToolContext::default()
    };
    let out = run_in(json!({"command": "pwd"}), gone).await;
    assert!(out.is_error);
    assert_eq!(
        text(&out),
        format!(
            "Working directory does not exist: {}\nCannot execute bash commands.",
            dir.display()
        )
    );

    let cancelled = ctx();
    cancelled.cancel.cancel();
    assert_eq!(
        text(&run_in(json!({"command": "true"}), cancelled).await),
        "Command aborted"
    );
}

#[tokio::test]
async fn timeout_kills_the_group() {
    let start = Instant::now();
    let out = settled(json!({"command": "sleep 30 & echo $!; wait", "timeout": 0.5})).await;
    assert!(start.elapsed() < Duration::from_secs(5));
    let t = text(&out);
    assert!(out.is_error);
    assert!(t.ends_with("\n\nCommand timed out after 0.5 seconds"), "{t}");
    assert_gone(first_line(&t));
}

#[tokio::test]
async fn timeout_after_shell_exit_names_background_writers() {
    let cmd = "(while true; do echo tick; sleep 0.02; done) & exit 4";
    let out = settled(json!({"command": cmd, "timeout": 0.4})).await;
    let t = text(&out);
    assert!(
        t.contains("Command timed out after 0.4 seconds. The shell exited with code 4 after 0"),
        "{t}"
    );
    assert!(t.ends_with("but background processes it started kept writing output until the timeout."));
}

/// A command whose background writer left the process group (`setsid`), so the kill does not reach it: it writes every
/// 20 ms for `secs` seconds. The shell waits until it writes: on a busy machine it starts later than the shell ends.
fn escaped_writer(secs: u32) -> String {
    let writes = secs * 50;
    format!("setsid sh -c 'for i in $(seq {writes}); do echo tick; sleep 0.02; done' & sleep 0.3; echo started")
}

#[tokio::test]
async fn a_writer_that_left_the_group_does_not_hold_the_call_past_its_timeout() {
    let start = Instant::now();
    let out = settled(json!({"command": escaped_writer(8), "timeout": 0.5})).await;
    assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());
    assert!(
        text(&out).contains("Command timed out after 0.5 seconds"),
        "{}",
        text(&out)
    );
}

#[tokio::test]
async fn a_writer_that_left_the_group_does_not_hold_a_cancelled_call() {
    let ctx = ctx();
    let cancel = ctx.cancel.clone();
    let start = Instant::now();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        cancel.cancel();
    });
    let out = run_in(json!({"command": escaped_writer(8)}), ctx).await;
    assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());
    assert!(text(&out).ends_with("Command aborted"), "{}", text(&out));
}

#[tokio::test]
async fn a_flood_of_output_does_not_hold_off_the_timeout() {
    let start = Instant::now();
    let out = settled(json!({"command": "yes", "timeout": 1})).await;
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    assert!(text(&out).contains("Command timed out after 1 seconds"));
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// The engine exits right after it stopped its jobs: the runtime ends before the two seconds a terminated group gets.
#[test]
fn a_job_that_ignores_sigterm_does_not_outlive_the_runtime() {
    let runtime = runtime();
    let pid = runtime.block_on(async {
        let command = "trap '' TERM; sleep 30 & echo $!; wait; sleep 30";
        let args = json!({"command": command, "background": true});
        let ToolOutcome::Pending(mut job) = BashTool::default().execute("c".into(), args, ctx()).await.unwrap() else {
            panic!("expected a job");
        };
        let mut progress = job.progress.take().unwrap();
        let pid = loop {
            match progress.recv().await.unwrap() {
                JobProgress::LastLine(line) if !line.is_empty() => break line,
                _ => {}
            }
        };
        job.cancel.cancel();
        // The command's task sees the cancel and sends the SIGTERM.
        tokio::time::sleep(Duration::from_millis(200)).await;
        pid
    });
    drop(runtime);
    assert_gone(&pid);
}

/// The exit's last step: nobody has to have seen the cancel yet. (It ends the commands of the whole process: nextest runs
/// each test in its own.)
#[tokio::test]
async fn finishing_the_groups_ends_a_command_that_was_never_cancelled() {
    let command = "trap '' TERM; sleep 30 & echo $!; wait; sleep 30";
    let (_job, sleeper) = background_job(command).await;
    let start = Instant::now();
    spidair_tools::process::finish_group_kills();
    assert!(start.elapsed() >= Duration::from_secs(1), "the group got its grace");
    assert_gone(&sleeper);
}

/// Whether process `pid` runs (a zombie has ended).
fn runs(pid: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| !stat.contains(") Z"))
}

/// The programs that three commands left running: one for the session, one that was detached and one opened for the user.
async fn left_programs() -> [String; 3] {
    let dir = tempfile::tempdir().unwrap();
    // As `xdg-open` does: the program goes on when it returns.
    let opener = "#!/bin/sh\nsleep 30 >/dev/null 2>&1 &\necho $!\n";
    std::fs::write(dir.path().join("xdg-open"), opener).unwrap();
    let open = format!(
        "chmod +x '{0}/xdg-open'; PATH=\"{0}:$PATH\" xdg-open a.pdf",
        dir.path().display()
    );
    let mut pids = Vec::new();
    for command in [
        "sleep 30 >/dev/null 2>&1 & echo $!",
        "nohup sleep 30 >/dev/null 2>&1 & echo $!",
        &open,
    ] {
        pids.push(first_line(&text(&run(command).await)).to_owned());
    }
    pids.try_into().unwrap()
}

/// `server &` ends with the engine. What was detached from it, or opened for the user, is not the engine's to end.
#[tokio::test]
async fn the_exit_ends_what_a_command_left_running_unless_it_was_meant_to_stay() {
    let [session, detached, opened] = left_programs().await;
    // A `nohup` that the command does not show: the exit is the hang-up of a terminal. It holds once the program runs.
    let dir = tempfile::tempdir().unwrap();
    let script =
        "nohup sh -c 'echo up > up; exec sleep 30' >/dev/null 2>&1 &\necho $!\nuntil [ -s up ]; do sleep 0.02; done\n";
    std::fs::write(dir.path().join("start.sh"), script).unwrap();
    let started = run(&format!("cd '{}' && bash start.sh", dir.path().display())).await;
    let hidden = first_line(&text(&started)).to_owned();
    // The commands after it do not end it.
    assert!(runs(&session));
    spidair_tools::process::finish_group_kills();
    assert_gone(&session);
    std::thread::sleep(Duration::from_millis(200));
    let kept = [&detached, &opened, &hidden].map(|pid| runs(pid));
    for pid in [detached, opened, hidden] {
        let _ = std::process::Command::new("kill").arg(pid).status();
    }
    assert_eq!(kept, [true; 3]);
}

/// A run of one prompt (`-p`) leaves nothing behind that a command detached, also when it ignores the hang-up and SIGTERM.
#[tokio::test]
async fn the_exit_of_a_print_run_ends_what_was_detached_too() {
    spidair_tools::process::end_everything_at_exit();
    let [session, detached, opened] = left_programs().await;
    let stubborn = run("nohup bash -c 'trap \"\" TERM; sleep 30; sleep 30' >/dev/null 2>&1 & echo $!; sleep 0.3").await;
    let stubborn = first_line(&text(&stubborn)).to_owned();
    spidair_tools::process::finish_group_kills();
    for pid in [&session, &detached, &stubborn] {
        assert_gone(pid);
    }
    let kept = runs(&opened);
    let _ = std::process::Command::new("kill").arg(opened).status();
    assert!(kept, "it may hold work that is not saved");
}

/// A background job running `command`, and the first line it printed.
async fn background_job(command: &str) -> (spidair_types::Job, String) {
    let args = json!({"command": command, "background": true});
    let ToolOutcome::Pending(mut job) = BashTool::default().execute("c".into(), args, ctx()).await.unwrap() else {
        panic!("expected a job");
    };
    let mut progress = job.progress.take().unwrap();
    let line = loop {
        let report = progress.recv().await.unwrap();
        if let JobProgress::LastLine(line) = report
            && !line.is_empty()
        {
            break line;
        }
    };
    (job, line)
}

/// A job that ends at the SIGTERM does not hold the exit for the grace.
#[test]
fn a_job_that_ends_at_sigterm_does_not_delay_the_exit() {
    let runtime = runtime();
    runtime.block_on(async {
        let args = json!({"command": "sleep 30", "background": true});
        let ToolOutcome::Pending(job) = BashTool::default().execute("c".into(), args, ctx()).await.unwrap() else {
            panic!("expected a job");
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        job.cancel.cancel();
        tokio::time::sleep(Duration::from_millis(50)).await;
    });
    let start = Instant::now();
    drop(runtime);
    assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
}

#[tokio::test]
async fn cancel_kills_the_group() {
    let c = ctx();
    let cancel: CancelToken = c.cancel.clone();
    let task = tokio::spawn(run_in(json!({"command": "trap '' TERM; sleep 30 & echo $!; wait"}), c));
    tokio::time::sleep(Duration::from_millis(300)).await;
    cancel.cancel();
    let out = task.await.unwrap();
    let t = text(&out);
    assert!(out.is_error);
    assert!(t.ends_with("\n\nCommand aborted"), "{t}");
    assert_gone(first_line(&t));
}

/// The operator's Esc (a cancel of the call while the run goes on) ends the call at once: the command goes on as a job,
/// which says it was interrupted by the operator. Cancelling the job kills its group.
#[tokio::test]
async fn an_interrupt_moves_the_command_to_the_background() {
    let mut c = ctx();
    c.updates = c.updates.with_run(CancelToken::new());
    let cancel: CancelToken = c.cancel.clone();
    let tool = BashTool::default();
    let call = tool.execute(
        "c".into(),
        json!({"command": "trap '' TERM; sleep 30 & echo $!; wait"}),
        c,
    );
    let esc = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel();
    };
    let (outcome, ()) = tokio::join!(call, esc);
    let ToolOutcome::Pending(job) = outcome.unwrap() else {
        panic!("expected Pending")
    };
    assert!(
        job.receipt
            .starts_with("Interrupted by the operator. Moved to background as job"),
        "{}",
        job.receipt
    );
    assert!(!job.cancel.is_cancelled(), "the command keeps running");
    job.cancel.cancel();
    let out = tokio::time::timeout(Duration::from_secs(10), job.result)
        .await
        .unwrap()
        .unwrap();
    let t = text(&out);
    assert!(out.is_error);
    assert!(t.ends_with("\n\nCommand aborted"), "{t}");
    assert_gone(first_line(&t));
}

#[tokio::test]
async fn long_output_keeps_the_tail_and_saves_the_rest() {
    let out = run("seq 1 5000").await;
    let t = text(&out);
    assert!(t.starts_with("3001\n") && !out.is_error, "{}", &t[..40]);
    let details = out.details.unwrap();
    let path = details["fullOutputPath"].as_str().unwrap();
    assert!(t.ends_with(&format!(
        "5000\n\n[Showing lines 3001-5000 of 5000. Full output: {path}]"
    )));
    assert_eq!(details["truncation"]["truncatedBy"], "lines");
    assert_eq!(details["truncation"]["totalLines"], 5000);
    assert_eq!(details["truncation"]["outputLines"], 2000);
    let full = std::fs::read_to_string(path).unwrap();
    assert_eq!(full.lines().count(), 5000);
    assert!(full.starts_with("1\n2\n"));
    std::fs::remove_file(path).unwrap();

    let out = run("seq 1 20000 | sed 's/$/ xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx/'").await;
    let t = text(&out);
    let path = out.details.as_ref().unwrap()["fullOutputPath"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        t.contains(" of 20000 (50.0KB limit). Full output: "),
        "{}",
        &t[t.len() - 120..]
    );
    std::fs::remove_file(path).unwrap();

    let out = run("head -c 200000 /dev/zero | tr '\\0' a").await;
    let t = text(&out);
    let path = out.details.as_ref().unwrap()["fullOutputPath"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(t.ends_with(&format!(
        "[Showing last 50.0KB of line 1 (line is 195.3KB). Full output: {path}]"
    )));
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 200_000);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn partial_output_arrives_while_running() {
    let (updates, mut rx) = ToolUpdates::channel();
    let c = ToolContext { updates, ..ctx() };
    let task = tokio::spawn(run_in(json!({"command": "echo first; sleep 0.5; echo second"}), c));
    assert_eq!(rx.recv().await.unwrap(), ToolOutput::default());
    let first = rx.recv().await.unwrap();
    assert_eq!(text(&first), "first\n");
    assert!(!task.is_finished());
    let out = task.await.unwrap();
    assert_eq!(text(&out), "first\nsecond\n");
    let mut last = None;
    while let Ok(u) = rx.try_recv() {
        last = Some(u);
    }
    assert_eq!(text(&last.unwrap()), "first\nsecond\n");
}

#[tokio::test]
async fn a_command_has_no_controlling_terminal() {
    // The session id shows it on any runner: the shell leads its own session, so it has no terminal even where the
    // test's own process has one.
    let out = run("echo $$; ps -o sid= -p $$; ps -o tty= -p $$").await;
    let t = text(&out);
    let fields: Vec<&str> = t.split_whitespace().collect();
    assert_eq!(fields, [fields[0], fields[0], "?"], "{t}");
}

#[tokio::test]
async fn reading_the_terminal_fails_at_once() {
    let start = Instant::now();
    let out = run("echo $$; ps -o sid= -p $$; cat /dev/tty").await;
    let t = text(&out);
    assert!(out.is_error, "{t}");
    // Failing on a runner without a terminal proves nothing: the shell must also be in a session of its own.
    let fields: Vec<&str> = t.split_whitespace().take(2).collect();
    assert_eq!(fields, [fields[0], fields[0]], "{t}");
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn background_job_completes() {
    let outcome = BashTool::default()
        .execute(
            "c".into(),
            json!({"command": "sleep 0.2; echo done; exit 2", "background": true}),
            ctx(),
        )
        .await
        .unwrap();
    let ToolOutcome::Pending(job) = outcome else {
        panic!("expected Pending")
    };
    assert!(
        job.receipt.starts_with(&format!(
            "Moved to background as job {} after 0s; it keeps running.",
            job.id
        )),
        "{}",
        job.receipt
    );
    let out = job.result.await.unwrap();
    assert!(out.is_error);
    assert_eq!(text(&out), "done\nexit 2 (last command)");
}

#[tokio::test]
async fn background_job_cancel_kills_the_group() {
    let outcome = BashTool::default()
        .execute(
            "c".into(),
            json!({"command": "sleep 30 & echo $!; wait", "background": true}),
            ctx(),
        )
        .await
        .unwrap();
    let ToolOutcome::Pending(job) = outcome else {
        panic!("expected Pending")
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    job.cancel.cancel();
    let out = job.result.await.unwrap();
    let t = text(&out);
    assert!(t.ends_with("\n\nCommand aborted"), "{t}");
    assert_gone(first_line(&t));
}

#[tokio::test]
async fn null_optional_arguments_mean_missing() {
    let omitted = run_in(json!({ "command": "echo hi" }), ctx()).await;
    let nulls = run_in(
        json!({ "command": "echo hi", "timeout": null, "background": null }),
        ctx(),
    )
    .await;
    assert_eq!((text(&nulls), nulls.is_error), (text(&omitted), omitted.is_error));
    assert_eq!(text(&nulls).trim(), "hi");
    let out = run_in(json!({ "command": null }), ctx()).await;
    assert!(out.is_error);
    assert!(text(&out).starts_with("Invalid arguments:"), "{}", text(&out));
}

#[tokio::test]
async fn a_command_still_running_after_the_grace_moves_to_the_background() {
    let tool = BashTool::with_grace(Duration::from_millis(100));
    let outcome = tool
        .execute("c".into(), json!({"command": "sleep 0.5; echo done"}), ctx())
        .await
        .unwrap();
    let ToolOutcome::Pending(job) = outcome else {
        panic!("expected Pending")
    };
    assert!(
        job.receipt.starts_with(&format!(
            "Moved to background as job {} after 0s; it keeps running.",
            job.id
        )),
        "{}",
        job.receipt
    );
    assert!(job.receipt.contains("Output so far: "), "{}", job.receipt);
    assert!(
        job.receipt
            .contains("Its result arrives as a message by itself when it ends: do not poll"),
        "{}",
        job.receipt
    );
    let out = job.result.await.unwrap();
    assert!(!out.is_error);
    assert_eq!(text(&out), "done\n");
}

#[tokio::test]
async fn a_short_command_stays_in_the_foreground() {
    let tool = BashTool::with_grace(Duration::from_secs(2));
    let outcome = tool
        .execute("c".into(), json!({"command": "echo hi"}), ctx())
        .await
        .unwrap();
    let ToolOutcome::Done(out) = outcome else {
        panic!("expected Done")
    };
    assert_eq!(text(&out).trim(), "hi");
}

#[tokio::test]
async fn an_operator_message_moves_a_running_command_to_the_background() {
    let (tx, rx) = tokio::sync::watch::channel(false);
    let (updates, _partials) = ToolUpdates::channel();
    let ctx = ToolContext {
        cwd: std::env::temp_dir(),
        updates: updates.with_preempt(rx),
        ..ToolContext::default()
    };
    let started = Instant::now();
    let call = tokio::spawn(async move {
        BashTool::default()
            .execute("c".into(), json!({"command": "sleep 30"}), ctx)
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    tx.send_replace(true);
    let ToolOutcome::Pending(job) = call.await.unwrap() else {
        panic!("expected Pending")
    };
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the call waited for the grace"
    );
    assert!(job.receipt.contains("Moved to background as job"), "{}", job.receipt);
    job.cancel.cancel();
    assert!(job.result.await.unwrap().is_error);
}

#[tokio::test]
async fn the_timeout_still_kills_a_backgrounded_command() {
    let tool = BashTool::with_grace(Duration::from_millis(50));
    let outcome = tool
        .execute("c".into(), json!({"command": "sleep 30", "timeout": 2}), ctx())
        .await
        .unwrap();
    let ToolOutcome::Pending(job) = outcome else {
        panic!("expected Pending")
    };
    assert!(
        job.receipt.contains("It is still killed after 2s in total."),
        "{}",
        job.receipt
    );
    let out = job.result.await.unwrap();
    assert!(out.is_error);
    assert!(
        text(&out).contains("Command timed out after 2 seconds"),
        "{}",
        text(&out)
    );
}

#[tokio::test]
async fn a_background_job_reports_its_last_line_as_it_changes() {
    let tool = BashTool::with_grace(Duration::from_millis(50));
    let outcome = tool
        .execute(
            "c".into(),
            json!({"command": "echo first; sleep 0.3; echo second; sleep 0.1"}),
            ctx(),
        )
        .await
        .unwrap();
    let ToolOutcome::Pending(mut job) = outcome else {
        panic!("expected Pending")
    };
    let mut lines = job.progress.take().expect("a background command reports its progress");
    // The relay ends with the command's output, so the reports end too.
    let mut seen = Vec::new();
    let mut pid = None;
    while let Some(report) = lines.recv().await {
        match report {
            JobProgress::Pid(p) => pid = Some(p),
            JobProgress::LastLine(line) => seen.push(line),
        }
    }
    assert!(pid.is_some(), "the process id is reported");
    assert!(seen.iter().any(|l| l == "first"), "{seen:?}");
    assert_eq!(seen.last().map(String::as_str), Some("second"), "{seen:?}");
    assert!(!job.result.await.unwrap().is_error);
}

#[tokio::test]
async fn a_background_job_result_carries_the_exit_code() {
    let tool = BashTool::with_grace(Duration::from_millis(50));
    let outcome = tool
        .execute("c".into(), json!({"command": "sleep 0.2; exit 3"}), ctx())
        .await
        .unwrap();
    let ToolOutcome::Pending(job) = outcome else {
        panic!("expected Pending")
    };
    let out = job.result.await.unwrap();
    assert!(out.is_error);
    assert_eq!(out.details.as_ref().and_then(|d| d.get("exitCode")), Some(&json!(3)));
}

/// A command whose own text holds `marker` runs `pgrep -f` and `kill` on it: the tool's shell is not one of the
/// processes it matches, so the command finishes and prints its later output.
#[tokio::test]
async fn pgrep_of_the_command_text_does_not_match_the_tool_shell() {
    let marker = format!("selfmatch-marker-{}", std::process::id());
    let cmd = format!("for p in $(pgrep -f {marker}); do kill $p; done; echo done");
    let out = run(&cmd).await;
    assert!(!out.is_error, "{}", text(&out));
    assert_eq!(text(&out), "done\n");
}

/// `kill $(pgrep -f marker)` ends the process started with the marker and nothing else: the command's own shell,
/// whose text holds the marker too, keeps running.
#[tokio::test]
async fn kill_of_pgrep_ends_only_the_marked_process() {
    let marker = format!("killonly-marker-{}", std::process::id());
    let mut victim = std::process::Command::new("sh")
        .args(["-c", &format!("sleep 30; : {marker}")])
        // No inherited stdio: the orphaned `sleep` keeps running after its shell is killed, and an inherited handle
        // would make the test runner report a leak.
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let out = run(&format!("kill $(pgrep -f {marker}); echo killed")).await;
    assert!(!out.is_error, "{}", text(&out));
    assert_eq!(text(&out), "killed\n");
    let start = Instant::now();
    let status = loop {
        if let Some(status) = victim.try_wait().unwrap() {
            break status;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the marked process still runs"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(!status.success());
}

/// The command's text reaches the shell as a script file: the file is private while the command runs and gone once
/// it has ended, after a normal end and after a timeout.
#[tokio::test]
async fn the_command_script_is_private_and_removed_after_the_run() {
    let out = run("echo \"$0\"; stat -c %a \"$0\"").await;
    let shown = text(&out);
    let [path, mode] = shown.lines().collect::<Vec<_>>()[..] else {
        panic!("{shown}")
    };
    assert!(Path::new(path).starts_with(std::env::temp_dir()), "{path}");
    assert_eq!(mode, "600");
    assert!(!Path::new(path).exists(), "{path} is left behind");

    let out = settled(json!({"command": "echo \"$0\"; sleep 30", "timeout": 0.5})).await;
    let t = text(&out);
    let path = first_line(&t);
    assert!(out.is_error);
    assert!(!Path::new(path).exists(), "{path} is left behind");
}

/// `server &` in a command: what it leaves running is left alone when the command ends.
#[tokio::test]
async fn a_process_the_command_left_behind_keeps_running() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("alive");
    let command = format!(
        "(sleep 0.3; echo alive > '{}') >/dev/null 2>&1 & echo started",
        file.display()
    );
    let out = run(&command).await;
    assert_eq!((text(&out).as_str(), out.is_error), ("started\n", false));
    let start = Instant::now();
    while std::fs::read_to_string(&file).unwrap_or_default() != "alive\n" {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "it was ended with the command"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Starts `command` as a background job and waits for its first output line.
async fn started_job(command: &str) -> (spidair_types::Job, String) {
    let args = json!({"command": command, "background": true});
    let ToolOutcome::Pending(mut job) = BashTool::default().execute("c".into(), args, ctx()).await.unwrap() else {
        panic!("expected a job");
    };
    let mut progress = job.progress.take().unwrap();
    loop {
        match progress.recv().await.unwrap() {
            JobProgress::LastLine(line) if !line.is_empty() => return (job, line),
            _ => {}
        }
    }
}

/// The engine ends without a cancel (its runtime stops): the job's whole group goes with it, not only its shell.
#[test]
fn a_running_job_does_not_outlive_the_runtime() {
    let runtime = runtime();
    let (_job, pid) = runtime.block_on(started_job("sleep 30 & echo $!; wait"));
    drop(runtime);
    assert_gone(&pid);
}

/// A job that cleans up on SIGTERM (a server that removes its lock) gets to finish that when the engine exits meanwhile.
#[test]
fn a_job_that_cleans_up_on_sigterm_is_given_the_time_when_the_engine_exits() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cleaned");
    let runtime = runtime();
    runtime.block_on(async {
        let command = format!(
            "(trap 'sleep 0.3; echo cleaned > \"{}\"; exit' TERM; echo ready; while :; do sleep 0.05; done) & wait",
            file.display()
        );
        let (job, _) = started_job(&command).await;
        job.cancel.cancel();
        // The command's task sees the cancel and sends the SIGTERM.
        tokio::time::sleep(Duration::from_millis(50)).await;
    });
    drop(runtime);
    assert_eq!(std::fs::read_to_string(&file).unwrap_or_default(), "cleaned\n");
}

/// The notice of a job names a log with its output so far.
#[tokio::test]
async fn the_log_of_a_job_holds_its_output() {
    let args = json!({"command": "echo first; sleep 0.2; echo second", "background": true});
    let ToolOutcome::Pending(mut job) = BashTool::default().execute("c".into(), args, ctx()).await.unwrap() else {
        panic!("expected a job");
    };
    let log = job.logs[0].clone();
    assert!(job.receipt.contains(&log.display().to_string()), "{}", job.receipt);
    // The reports end once the log has the last output.
    let mut progress = job.progress.take().unwrap();
    while progress.recv().await.is_some() {}
    let written = std::fs::read_to_string(&log).unwrap();
    std::fs::remove_file(&log).unwrap();
    assert_eq!(written, "first\nsecond\n");
}

/// Binary output with no start of a character in it: the call still ends, and all of it is in the file.
#[tokio::test]
async fn output_that_is_no_text_at_all_is_saved_whole() {
    let out = run("head -c 420000 /dev/zero | tr '\\0' '\\200'").await;
    assert!(!out.is_error, "{}", text(&out));
    let details = out.details.unwrap();
    let path = details["fullOutputPath"].as_str().unwrap();
    let saved = std::fs::read(path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert_eq!(saved.len(), 420_000);
    assert!(saved.iter().all(|b| *b == 0x80));
}

/// Runs a command as the user's own, with the partial outputs it sent.
async fn user_run(command: &str, cancel: &CancelToken) -> (spidair_tools::UserRun, Vec<String>) {
    let (updates, mut partials) = ToolUpdates::channel();
    let run = spidair_tools::run_user(command, &std::env::temp_dir(), cancel, &updates).await;
    drop(updates);
    let mut seen = Vec::new();
    while let Some(partial) = partials.recv().await {
        seen.push(text(&partial));
    }
    (run.unwrap(), seen)
}

#[tokio::test]
async fn a_users_command_gives_its_output_and_code_without_the_tools_words() {
    let (run, seen) = user_run("pwd; echo err >&2; exit 3", &CancelToken::new()).await;
    let here = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    assert_eq!(run.output, format!("{}\nerr", here.display()));
    assert_eq!((run.exit_code, run.cancelled, run.truncated), (Some(3), false, false));
    assert!(
        seen.last().unwrap().contains("err"),
        "the output is shown as it grows: {seen:?}"
    );

    let (silent, _) = user_run("true", &CancelToken::new()).await;
    assert_eq!((silent.output.as_str(), silent.exit_code), ("", Some(0)));
}

#[tokio::test]
async fn a_stopped_users_command_ends_with_everything_it_started() {
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        stop.cancel();
    });
    let (run, _) = user_run("sleep 300 & echo $!; wait", &cancel).await;
    assert!(run.cancelled);
    assert_eq!(run.exit_code, None);
    assert_gone(run.output.trim());
}

#[tokio::test]
async fn a_long_output_of_a_users_command_is_its_tail_and_a_file_with_all_of_it() {
    let (run, _) = user_run("seq 1 5000", &CancelToken::new()).await;
    assert!(run.truncated);
    assert!(
        run.output.starts_with("3001\n") && run.output.ends_with("\n5000"),
        "{}",
        run.output.len()
    );
    let path = run.full_output_path.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 5000);
    std::fs::remove_file(path).unwrap();
}
