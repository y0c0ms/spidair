//! Bash tool behaviours found unpinned by mutation testing (`cargo mutants -p spidair-tools`): limits at their exact
//! edges, the bounded tail of huge output, update throttling and the process group kill on drop.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers fail loudly")]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spidair_tools::BashTool;
use spidair_types::{Tool, ToolContext, ToolOutcome, ToolOutput, ToolUpdates, blocks_text};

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

/// Runs `command`; returns its text and output, with the saved full output file removed.
async fn run(command: &str) -> (String, ToolOutput) {
    let out = run_in(json!({ "command": command }), ctx()).await;
    if let Some(path) = out.details.as_ref().and_then(|d| d["fullOutputPath"].as_str()) {
        std::fs::remove_file(path).unwrap();
    }
    (blocks_text(&out.content), out)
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

#[tokio::test]
async fn the_maximum_timeout_itself_is_valid() {
    let out = run_in(json!({"command": "echo ok", "timeout": 2_147_483.647}), ctx()).await;
    assert_eq!((blocks_text(&out.content).as_str(), out.is_error), ("ok\n", false));
}

#[tokio::test]
async fn dropping_a_running_call_kills_its_process_group() {
    let (updates, mut rx) = ToolUpdates::channel();
    let c = ToolContext { updates, ..ctx() };
    let task = tokio::spawn(run_in(json!({"command": "sleep 30 & echo $!; wait"}), c));
    assert_eq!(rx.recv().await.unwrap(), ToolOutput::default());
    let first = rx.recv().await.unwrap();
    let pid = blocks_text(&first.content).trim().to_owned();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_gone(&pid);
}

#[tokio::test]
async fn partial_updates_are_throttled() {
    let (updates, mut rx) = ToolUpdates::channel();
    let c = ToolContext { updates, ..ctx() };
    let start = Instant::now();
    let out = run_in(
        json!({"command": "for i in $(seq 1 30); do echo $i; sleep 0.01; done"}),
        c,
    )
    .await;
    let elapsed_ms = start.elapsed().as_millis();
    assert!(blocks_text(&out.content).ends_with("29\n30\n"));
    let mut updates: u128 = 0;
    while rx.try_recv().is_ok() {
        updates += 1;
    }
    // At most one update per 100ms of the run (plus the initial empty one and the final flush), not one per line.
    // Bounded by the measured run time so a slow machine cannot fail it.
    let bound = elapsed_ms / 100 + 3;
    assert!(updates <= bound, "{updates} updates in {elapsed_ms}ms");
}

#[tokio::test]
async fn a_lone_newline_is_output() {
    let (text, out) = run("printf '\\n'").await;
    assert_eq!(
        (text.as_str(), out.is_error, out.details),
        ("\n", false, Some(json!({"exitCode": 0})))
    );
}

#[tokio::test]
async fn an_unterminated_last_line_counts_as_a_line() {
    let (text, out) = run("seq 1 2999; printf 3000").await;
    let details = out.details.unwrap();
    assert!(
        text.contains("2999\n3000\n\n[Showing lines 1001-3000 of 3000. Full output: "),
        "{}",
        &text[text.len() - 120..]
    );
    assert_eq!(details["truncation"]["totalLines"], 3000);
    assert_eq!(details["truncation"]["outputLines"], 2000);
}

#[tokio::test]
async fn output_exactly_at_the_limits_is_not_truncated() {
    let (text, out) = run("head -c 51200 /dev/zero | tr '\\0' a").await;
    assert_eq!((text.len(), out.details), (51_200, Some(json!({"exitCode": 0}))));
    let (text, out) = run("seq 1 2000").await;
    assert_eq!(
        (text.lines().count(), out.details),
        (2000, Some(json!({"exitCode": 0})))
    );
}

#[tokio::test]
async fn a_huge_line_keeps_its_last_50kb() {
    // Over 8 x 50KB the rolling tail is trimmed; it must keep the end of the line, whatever its bytes.
    for ch in ['a', '@'] {
        let (text, out) = run(&format!("head -c 420000 /dev/zero | tr '\\0' '{ch}'")).await;
        let want = format!(
            "{}\n\n[Showing last 50.0KB of line 1 (line is 410.2KB). Full output: ",
            ch.to_string().repeat(51_200)
        );
        assert!(text.starts_with(&want), "{ch}: {}", &text[..60.min(text.len())]);
        assert_eq!(out.details.unwrap()["truncation"]["truncatedBy"], "bytes");
    }
}

#[tokio::test]
async fn a_huge_line_followed_only_by_a_newline_keeps_its_end() {
    let (text, _) = run("head -c 420000 /dev/zero | tr '\\0' a; echo").await;
    assert!(text.starts_with(&"a".repeat(51_200)), "{}", &text[..60.min(text.len())]);
}

#[tokio::test]
async fn short_tail_after_a_huge_line_reports_the_byte_limit() {
    // The trimmed tail drops the partial huge line; what is left fits, but the whole output was over 50KB.
    let (text, out) = run("head -c 420000 /dev/zero | tr '\\0' a; printf '\\nend\\n'").await;
    assert!(
        text.starts_with("end\n\n\n[Showing lines 2-2 of 2 (50.0KB limit). Full output: "),
        "{text}"
    );
    let details = out.details.unwrap();
    assert_eq!(details["truncation"]["truncatedBy"], "bytes");
    assert_eq!(details["truncation"]["totalBytes"], 420_005);
}
