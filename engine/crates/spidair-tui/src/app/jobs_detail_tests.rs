//! App-level tests of the Jobs tab's detail pane and its click selection: a bash job's full command and live log tail,
//! a subagent run's task, model, budget and current tool, a finished run's output, and a click selecting a row.
//! Everything goes through [`App`] on a `TestBackend` with fixture files, so these run on every platform (Windows
//! included): no PTY and no Unix-only path is used.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use spidair_budget::Limits;
use spidair_subagents::{RunNode, RunStatus};
use spidair_types::{AgentEvent, ThinkingLevel};
use tempfile::TempDir;

use super::{App, AppCommand};
use crate::theme::Theme;

const WIDTH: u16 = 160;
const HEIGHT: u16 = 80;
const NONE: KeyModifiers = KeyModifiers::NONE;
/// How long a fixture detail read may take to show on screen (the read runs on a thread).
const WAIT: Duration = Duration::from_secs(10);

/// A key press through the terminal, as the UI loop delivers it.
fn press(app: &mut App, code: KeyCode, mods: KeyModifiers, now: Instant) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, mods)), now)
}

/// The whole screen as text, trailing blanks trimmed.
fn screen(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    (0..HEIGHT)
        .map(|y| {
            let row: String = (0..WIDTH).map(|x| buf[(x, y)].symbol()).collect::<Vec<_>>().concat();
            row.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The right-hand side panel's text, one line per screen row (the main area is left out: the transcript also shows the
/// job's command and receipt).
fn side_text(shown: &str) -> String {
    shown
        .lines()
        .filter_map(|line| line.rsplit_once('┃').map(|(_, side)| side.trim_end()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Draws and ticks until the side panel (not the transcript) contains `needle`; fails with the screen after [`WAIT`].
fn wait_for_side(app: &mut App, needle: &str) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        app.tick(Instant::now());
        let shown = screen(app);
        if side_text(&shown).contains(needle) {
            return shown;
        }
        assert!(
            Instant::now() < deadline,
            "the side panel never showed {needle:?}:\n{shown}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// An app with the Jobs tab current and focused, with panel motion off so the view is not caught mid-slide.
fn jobs_app() -> App {
    let mut app = App::new(Theme::default());
    app.side.set_low_motion(true);
    app.side.select("jobs");
    app.side.set_focused(true);
    app
}

/// The `(column, row)` of the first occurrence of `needle` inside the side panel (after its divider).
fn side_position(shown: &str, needle: &str) -> (u16, u16) {
    for (row, line) in shown.lines().enumerate() {
        let Some((left, side)) = line.rsplit_once('┃') else {
            continue;
        };
        if let Some(byte) = side.find(needle) {
            let before = side.get(..byte).map_or(0, |text| text.chars().count());
            let column = left.chars().count() + 1 + before;
            return (
                u16::try_from(column).expect("column fits"),
                u16::try_from(row).expect("row fits"),
            );
        }
    }
    panic!("{needle:?} is not in the side panel:\n{shown}");
}

/// A subagent run fixture at `dir` with its output at `dir/output.md`.
fn run_node(dir: &Path, id: &str, status: RunStatus) -> RunNode {
    RunNode {
        pid: None,
        id: id.to_owned(),
        parent: None,
        agent: "explore".to_owned(),
        model: Some("anthropic/sonnet".to_owned()),
        thinking: Some(ThinkingLevel::High),
        task: "short task title".to_owned(),
        status,
        depth: 0,
        cwd: dir.to_path_buf(),
        worktree: None,
        output: dir.join("output.md"),
        started_ms: 1_000,
        ended_ms: None,
        turns: 2,
        tool_calls: 3,
        tokens: 1_200,
        cache_read: 0,
        cost_usd: 0.12,
        subtree_tokens: 0,
        subtree_cost_usd: 0.0,
        allocation: Some(Limits {
            max_tokens: Some(5_000),
            max_cost_usd: Some(0.50),
            ..Limits::NONE
        }),
        activity: "reading".to_owned(),
        question: None,
        children: Vec::new(),
    }
}

#[test]
fn the_selected_bash_job_shows_its_full_command_and_live_log_tail() {
    let dir = TempDir::new().expect("tempdir");
    let log = dir.path().join("job-live.log");
    fs::write(&log, "history one\nhistory two\nlog-tail-marker-1111\n").expect("write log");
    let now = Instant::now();
    let mut app = jobs_app();
    let command = "cargo test --workspace --all-features -- profile-release -- --nocapture --command-tail-marker-9001";
    app.handle_agent(
        &AgentEvent::ToolExecutionStart {
            tool_call_id: "call-1".into(),
            tool_name: "bash".into(),
            args: json!({ "command": command }),
        },
        now,
    );
    app.handle_agent(
        &AgentEvent::JobStarted {
            job_id: "job-live".into(),
            tool_call_id: "call-1".into(),
            summary: "Moved to background as job job-live after 0s; it keeps running.".into(),
            log: Some(log.clone()),
        },
        now,
    );
    app.handle_agent(
        &AgentEvent::JobProgress {
            job_id: "job-live".into(),
            last_line: "progress-line".into(),
        },
        now,
    );
    // Full height shows the whole command and the log tail together.
    assert_eq!(
        press(&mut app, KeyCode::Enter, NONE, now),
        None,
        "enter expands the detail"
    );
    let shown = wait_for_side(&mut app, "command-tail-marker-9001");
    assert!(
        !side_text(&shown).contains("Moved to background as job job-live after 0s"),
        "the detail shows the full command, not the receipt:\n{shown}"
    );
    let shown = wait_for_side(&mut app, "log-tail-marker-1111");
    assert!(side_text(&shown).contains("log tail"), "{shown}");

    // The log is read again while the job runs: a new line reaches the tail.
    fs::write(&log, "newest line\nlive-tail-updated-2222\n").expect("rewrite log");
    let shown = wait_for_side(&mut app, "live-tail-updated-2222");
    assert!(side_text(&shown).contains("live-tail-updated-2222"), "{shown}");
}

#[test]
fn the_selected_run_shows_its_task_model_budget_and_current_tool() {
    let root = TempDir::new().expect("tempdir");
    let dir = root.path().join("run-detail");
    fs::create_dir_all(&dir).expect("run dir");
    fs::write(
        dir.join("task.md"),
        "# Outline\n\n1. Read the side panel\n2. Map the detail file\n\ntask-outline-tail-marker-5555\n",
    )
    .expect("write task");
    let events = [
        json!({"type": "message_end", "message": {"role": "assistant", "content": [{"type": "text", "text": "older assistant"}]}}),
        json!({"type": "tool_execution_start", "toolCallId": "t1", "toolName": "bash", "args": {"command": "cargo build --release"}}),
        json!({"type": "tool_execution_end", "toolCallId": "t1", "toolName": "bash"}),
        json!({"type": "message_end", "message": {"role": "assistant", "content": [{"type": "text", "text": "last-assistant-marker-3333"}]}}),
        json!({"type": "tool_execution_start", "toolCallId": "t2", "toolName": "read", "args": {"arg": "current-tool-4444"}}),
    ]
    .into_iter()
    .map(|event| event.to_string())
    .collect::<Vec<_>>()
    .join("\n");
    let events = format!("{events}\n");
    fs::write(dir.join("events.jsonl"), events).expect("write events");

    let now = Instant::now();
    let mut app = jobs_app();
    app.set_runs_dir(root.path().to_path_buf());
    app.set_runs(&[run_node(&dir, "run-detail", RunStatus::Running)], now);
    assert_eq!(
        press(&mut app, KeyCode::Enter, NONE, now),
        None,
        "enter expands the detail"
    );
    let shown = wait_for_side(&mut app, "task-outline-tail-marker-5555");
    let side = side_text(&shown);
    for needle in [
        "anthropic/sonnet",
        "thinking high",
        "tokens 1.2k/5.0k",
        "cost $0.12/$0.50",
        "state: running",
        "read",
        "\"arg\":\"current-tool-4444\"",
        "last-assistant-marker-3333",
    ] {
        assert!(side.contains(needle), "missing {needle:?} in the detail:\n{shown}");
    }
}

#[test]
fn a_finished_run_shows_its_output_md() {
    let root = TempDir::new().expect("tempdir");
    let dir = root.path().join("run-done");
    fs::create_dir_all(&dir).expect("run dir");
    fs::write(dir.join("output.md"), "the final report\noutput-marker-7777\n").expect("write output");
    let now = Instant::now();
    let mut app = jobs_app();
    app.set_runs_dir(root.path().to_path_buf());
    let mut node = run_node(&dir, "run-done", RunStatus::Done);
    node.ended_ms = Some(2_000);
    app.set_runs(&[node], now);
    assert_eq!(
        press(&mut app, KeyCode::Char('f'), NONE, now),
        None,
        "f shows finished rows"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter, NONE, now),
        None,
        "enter expands the detail"
    );
    let shown = wait_for_side(&mut app, "output-marker-7777");
    assert!(side_text(&shown).contains("state: done"), "{shown}");
}

#[test]
fn a_click_on_a_job_row_selects_it_and_shows_its_detail() {
    let now = Instant::now();
    let mut app = jobs_app();
    let first = format!("echo {} --first-command-tail-9003", "a".repeat(60));
    let second = format!("echo {} --second-command-tail-9002", "b".repeat(60));
    for (call, id, command) in [("call-a", "job-a", first), ("call-b", "job-b", second)] {
        app.handle_agent(
            &AgentEvent::ToolExecutionStart {
                tool_call_id: call.into(),
                tool_name: "bash".into(),
                args: json!({ "command": command }),
            },
            now,
        );
        app.handle_agent(
            &AgentEvent::JobStarted {
                job_id: id.into(),
                tool_call_id: call.into(),
                summary: format!("Moved to background as job {id} after 0s."),
                log: None,
            },
            now,
        );
    }
    let shown = wait_for_side(&mut app, "--first-command-tail-9003");
    let (column, row) = side_position(&shown, "job-b");
    let mouse = |kind| MouseEvent {
        kind,
        column,
        row,
        modifiers: NONE,
    };
    assert!(
        app.handle_terminal(Event::Mouse(mouse(MouseEventKind::Down(MouseButton::Left))), now)
            .is_none()
    );
    assert!(
        app.handle_terminal(Event::Mouse(mouse(MouseEventKind::Up(MouseButton::Left))), now)
            .is_none()
    );
    let shown = wait_for_side(&mut app, "--second-command-tail-9002");
    assert!(side_text(&shown).contains("job job-b"), "{shown}");
}

#[test]
fn two_runs_that_share_an_output_folder_each_show_their_own_task() {
    let root = TempDir::new().expect("tempdir");
    let shared = root.path().join("shared");
    fs::create_dir_all(&shared).expect("shared folder");
    for (id, task) in [("run-one", "task-of-run-one-1010"), ("run-two", "task-of-run-two-2020")] {
        let dir = root.path().join(id);
        fs::create_dir_all(&dir).expect("run dir");
        fs::write(dir.join("task.md"), task).expect("task");
    }
    let now = Instant::now();
    let mut app = jobs_app();
    app.set_runs_dir(root.path().to_path_buf());
    let nodes: Vec<RunNode> = ["run-one", "run-two"]
        .into_iter()
        .map(|id| run_node(&shared, id, RunStatus::Running))
        .collect();
    app.set_runs(&nodes, now);
    press(&mut app, KeyCode::Enter, NONE, now);
    let shown = wait_for_side(&mut app, "task-of-run-one-1010");
    assert!(!side_text(&shown).contains("task-of-run-two-2020"), "{shown}");
    press(&mut app, KeyCode::Down, NONE, now);
    let shown = wait_for_side(&mut app, "task-of-run-two-2020");
    assert!(!side_text(&shown).contains("task-of-run-one-1010"), "{shown}");
}

/// The job event pair of one bash call that became a background job, in the order the engine sends them.
fn job_events(call: &str, job: &str, command: &str) -> [AgentEvent; 3] {
    [
        AgentEvent::ToolExecutionStart {
            tool_call_id: call.into(),
            tool_name: "bash".into(),
            args: json!({ "command": command }),
        },
        AgentEvent::JobStarted {
            job_id: job.into(),
            tool_call_id: call.into(),
            summary: format!("Moved to background as job {job} after 0s."),
            log: None,
        },
        AgentEvent::ToolExecutionEnd {
            tool_call_id: call.into(),
            tool_name: "bash".into(),
            result: spidair_types::ToolOutput::text("moved to background"),
            duration_ms: Some(0),
        },
    ]
}

#[test]
fn the_command_is_shown_when_the_job_starts_before_or_after_its_tool_end() {
    let now = Instant::now();
    // The engine sends the job's start while the call runs, then the call's end (see `run_call` in spidair-agent).
    let mut engine_order = jobs_app();
    for event in job_events("call-engine", "job-engine", "echo engine-order-marker-1212") {
        engine_order.handle_agent(&event, now);
    }
    let shown = wait_for_side(&mut engine_order, "engine-order-marker-1212");
    assert!(
        !side_text(&shown).contains("Moved to background as job job-engine"),
        "{shown}"
    );

    // The other order: the end first, then the job's start, still with the command.
    let mut end_first = jobs_app();
    let [start, job, end] = job_events("call-late", "job-late", "echo end-first-marker-3434");
    end_first.handle_agent(&start, now);
    end_first.handle_agent(&end, now);
    end_first.handle_agent(&job, now);
    let shown = wait_for_side(&mut end_first, "end-first-marker-3434");
    assert!(
        !side_text(&shown).contains("Moved to background as job job-late"),
        "{shown}"
    );
}

#[test]
fn a_selected_job_follows_its_log_tail_without_a_key() {
    let dir = TempDir::new().expect("tempdir");
    let log = dir.path().join("job-tail.log");
    let lines = (1..=200)
        .map(|i| format!("log-line-{i:03}\n"))
        .collect::<Vec<_>>()
        .concat();
    fs::write(&log, lines).expect("write log");
    let now = Instant::now();
    let mut app = jobs_app();
    app.handle_agent(
        &AgentEvent::JobStarted {
            job_id: "job-tail".into(),
            tool_call_id: "call-tail".into(),
            summary: "tail -f".into(),
            log: Some(log),
        },
        now,
    );
    let shown = wait_for_side(&mut app, "log-line-200");
    assert!(
        !side_text(&shown).contains("log-line-001"),
        "the view starts at the tail:\n{shown}"
    );
    assert!(
        side_text(&shown).contains("  tail -f"),
        "the command stays above the tail it followed past:\n{shown}"
    );
}
