//! Tests of [`JobsView`] through [`SidePanel`]: the rows of both kinds, the three widths, the keys and their requests,
//! the filter, the finished toggle, the stale mark, the badges and hostile text.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use proptest::prelude::*;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_subagents::{RunNode, RunStatus};
use spidair_testkit::hostile::{cases, hostile_text};

use crate::prompt_frame::icons::IconMode;
use spidair_types::ThinkingLevel;

use super::super::{Badge, MouseOutcome, SidePanel, SideView, ViewRequest};
use super::*;
use crate::panel::motion;
use crate::panel::side::agents::AgentsView;
use crate::theme::Theme;

/// The unix time of the clock's anchor in every test: the view's `now` is `ANCHOR` ms after it.
const UNIX: u64 = 10_000_000;

fn node(id: &str, agent: &str, status: RunStatus, task: &str, activity: &str) -> RunNode {
    RunNode {
        cost_usd: 0.0,
        subtree_tokens: 0,
        subtree_cost_usd: 0.0,
        allocation: None,
        pid: None,
        id: id.to_owned(),
        parent: None,
        agent: agent.to_owned(),
        model: Some("anthropic/sonnet".to_owned()),
        thinking: Some(ThinkingLevel::High),
        task: task.to_owned(),
        status,
        depth: 0,
        cwd: PathBuf::from("/tmp"),
        worktree: None,
        output: PathBuf::from(format!("/tmp/out/{id}.md")),
        started_ms: UNIX - 120_000,
        ended_ms: None,
        turns: 3,
        tool_calls: 7,
        tokens: 0,
        cache_read: 0,
        activity: activity.to_owned(),
        question: None,
        children: Vec::new(),
    }
}

/// The view's start: a job begins at `t0`, a run begins two minutes before that.
fn t0() -> Instant {
    Instant::now()
}

/// The fixture the snapshots show: two jobs (one running with output, one failed), a run that works, a run that waits
/// for a reply and a run that finished. Rendered `95` seconds after `t0`.
fn fixture(t0: Instant) -> JobsView {
    let mut view = JobsView::new();
    view.set_clock(t0, UNIX);
    view.job_started(
        "job-1a2b3c4d",
        "cargo test --workspace --all-features",
        Some(PathBuf::from("/tmp/spidair-jobs/123/job-1a2b3c4d.log")),
        t0,
    );
    view.job_progress(
        "job-1a2b3c4d",
        "test result: running 42 tests",
        t0 + Duration::from_secs(30),
    );
    view.job_started("job-5e6f7a8b", "npm run build", None, t0 + Duration::from_secs(5));
    view.job_progress(
        "job-5e6f7a8b",
        "error TS2304: cannot find name",
        t0 + Duration::from_secs(6),
    );
    view.job_finished("job-5e6f7a8b", true, false, Some(1), t0 + Duration::from_secs(70));
    let runs = vec![
        node(
            "run-a1",
            "explore",
            RunStatus::Running,
            "map the panel tree",
            "reading src/panel.rs",
        ),
        node(
            "run-b2",
            "review",
            RunStatus::Waiting,
            "check the diff",
            "asks: which branch?",
        ),
        node("run-c3", "build", RunStatus::Done, "build the parser", "finished"),
    ];
    view.set_runs(&runs, t0);
    view
}

fn panel(mut view: JobsView) -> SidePanel {
    // A fixed shell, so the shell pane's idle line reads the same on every machine (its program and folder are the host's).
    view.shell = PanelTerminal::new("sh".to_owned(), PathBuf::from("/work/session"));
    let mut panel = SidePanel::new(vec![Box::new(view) as Box<dyn SideView>], true);
    panel.set_focused(true);
    panel
}

fn view(p: &mut SidePanel) -> &mut JobsView {
    p.view_mut::<JobsView>().expect("the jobs view")
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn typed(c: char) -> KeyEvent {
    key(KeyCode::Char(c))
}

/// Renders the panel over a `width`x`height` screen at `now` and returns the text rows.
fn screen_at(p: &mut SidePanel, width: u16, height: u16, now: Instant) -> Vec<String> {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    p.render(area, &mut buf, &Theme::default(), now);
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect()
}

fn screen(p: &mut SidePanel, width: u16, height: u16, t0: Instant) -> String {
    screen_at(p, width, height, t0 + Duration::from_secs(95)).join("\n")
}

#[test]
fn the_mixed_list_has_both_kinds_and_their_states_at_60_columns() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    let text = screen(&mut p, 60, 26, t0);
    assert!(text.contains("job-1a2b3c4d"), "{text}");
    assert!(text.contains("cargo test --workspace"), "{text}");
    assert!(text.contains("test result: running 42 tests"), "{text}");
    assert!(
        text.contains("/tmp/spidair-"),
        "the log path follows the last line:\n{text}"
    );
    assert!(text.contains("run-a1"), "{text}");
    assert!(text.contains("explore anthropic/sonnet high"), "{text}");
    assert!(text.contains("waiting"), "{text}");
    assert!(!text.contains("run-c3"), "finished rows are hidden until f:\n{text}");
    assert!(
        !text.contains("npm run build"),
        "a finished job is hidden until f:\n{text}"
    );
}

#[test]
fn header_says_jobs_with_the_running_count() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    let rows = screen_at(&mut p, 60, 26, t0 + Duration::from_secs(95));
    assert!(rows[0].contains("Jobs"), "{}", rows[0]);
    assert!(rows[0].contains("3 running"), "{}", rows[0]);
}

#[test]
fn snapshot_at_28_columns() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    insta::assert_snapshot!("jobs_28", screen(&mut p, 28, 26, t0));
}

#[test]
fn snapshot_at_40_columns() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    insta::assert_snapshot!("jobs_40", screen(&mut p, 40, 26, t0));
}

#[test]
fn snapshot_at_60_columns() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    insta::assert_snapshot!("jobs_60", screen(&mut p, 60, 26, t0));
}

#[test]
fn empty_state_says_what_lists_here_at_both_widths() {
    let t0 = t0();
    for width in [28, 60] {
        let mut p = panel(JobsView::new());
        let text = screen(&mut p, width, 8, t0);
        assert!(text.contains("no jobs or subagent runs"), "{width} cols:\n{text}");
    }
}

#[test]
fn f_shows_the_finished_rows_and_f_again_hides_them() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    assert!(p.handle_key(typed('f')));
    let shown = screen(&mut p, 60, 44, t0);
    assert!(shown.contains("run-c3"), "{shown}");
    assert!(shown.contains("npm run build"), "{shown}");
    assert!(shown.contains("f hide"), "{shown}");
    assert!(p.handle_key(typed('f')));
    assert!(!screen(&mut p, 60, 44, t0).contains("run-c3"));
}

#[test]
fn finished_rows_sit_below_the_running_ones_when_shown() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    p.handle_key(typed('f'));
    let text = screen(&mut p, 60, 44, t0);
    let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("{needle} missing:\n{text}"));
    assert!(at("job-1a2b3c4d") < at("npm run build"), "running first:\n{text}");
    assert!(at("run-b2") < at("run-c3"), "running first:\n{text}");
}

#[test]
fn down_and_up_move_the_selection_and_k_and_j_do_too() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    assert_eq!(
        view(&mut p).selected_row().map(|r| r.id.clone()),
        Some("job-1a2b3c4d".into())
    );
    assert!(p.handle_key(key(KeyCode::Down)));
    assert_eq!(view(&mut p).selected_row().map(|r| r.id.clone()), Some("run-a1".into()));
    assert!(p.handle_key(typed('j')));
    assert_eq!(view(&mut p).selected_row().map(|r| r.id.clone()), Some("run-b2".into()));
    assert!(p.handle_key(typed('k')));
    assert!(p.handle_key(key(KeyCode::Up)));
    assert!(!p.handle_key(key(KeyCode::Up)), "no row above the first");
}

#[test]
fn c_on_a_running_job_asks_to_cancel_it_and_c_on_a_run_asks_to_stop_the_run() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    assert!(p.handle_key(typed('c')));
    assert_eq!(
        view(&mut p).take_request(),
        Some(ViewRequest::StopJob {
            id: "job-1a2b3c4d".into(),
            title: "cargo test --workspace --all-features".into(),
        })
    );
    assert!(p.handle_key(key(KeyCode::Down)));
    assert!(p.handle_key(typed('c')));
    assert_eq!(
        view(&mut p).take_request(),
        Some(ViewRequest::StopRun {
            id: "run-a1".into(),
            title: "map the panel tree".into(),
        })
    );
}

#[test]
fn c_does_nothing_on_a_finished_row() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    p.handle_key(typed('f'));
    // Select the failed job, which sits below the running rows.
    while view(&mut p).selected_row().is_some_and(|r| !r.state.finished()) {
        assert!(p.handle_key(key(KeyCode::Down)));
    }
    assert!(!p.handle_key(typed('c')), "a finished row has nothing to stop");
    assert_eq!(view(&mut p).take_request(), None);
}

#[test]
fn s_asks_for_a_reply_on_a_run_and_does_nothing_on_a_job() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    assert!(!p.handle_key(typed('s')), "s on a job is not a reply");
    p.handle_key(key(KeyCode::Down));
    assert!(p.handle_key(typed('s')));
    assert_eq!(
        view(&mut p).take_request(),
        Some(ViewRequest::ReplyRun {
            id: "run-a1".into(),
            title: "map the panel tree".into(),
        })
    );
}

#[test]
fn o_opens_the_log_of_a_job_and_the_output_of_a_run_in_the_file_view() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    assert!(p.handle_key(typed('o')));
    assert_eq!(
        view(&mut p).take_request(),
        Some(ViewRequest::OpenEditView {
            path: PathBuf::from("/tmp/spidair-jobs/123/job-1a2b3c4d.log"),
            line: None,
        })
    );
    p.handle_key(key(KeyCode::Down));
    assert!(p.handle_key(typed('o')));
    assert_eq!(
        view(&mut p).take_request(),
        Some(ViewRequest::OpenEditView {
            path: PathBuf::from("/tmp/out/run-a1.md"),
            line: None,
        })
    );
}

#[test]
fn slash_opens_the_filter_and_typed_text_narrows_the_rows_by_title_or_id() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    assert!(p.handle_key(typed('/')));
    assert!(SideView::takes_text(view(&mut p)), "the filter line takes the text");
    for c in "cargo".chars() {
        assert!(p.handle_key(typed(c)));
    }
    let text = screen(&mut p, 60, 26, t0);
    assert!(text.contains("cargo test"), "{text}");
    assert!(!text.contains("map the panel tree"), "{text}");
    assert!(text.contains("filter: cargo"), "{text}");
    // enter keeps the filter and gives the keys back to the list.
    assert!(p.handle_key(key(KeyCode::Enter)));
    assert!(!SideView::takes_text(view(&mut p)));
    assert!(screen(&mut p, 60, 26, t0).contains("filter: cargo"));
    // esc clears it, and the rows come back.
    assert!(p.handle_key(key(KeyCode::Esc)));
    assert!(screen(&mut p, 60, 26, t0).contains("map the panel tree"));
    assert_the_filter_takes_an_id(&mut p);
}

fn assert_the_filter_takes_an_id(p: &mut SidePanel) {
    // An id narrows the rows too.
    assert!(p.handle_key(typed('/')));
    for c in "run-b2".chars() {
        assert!(p.handle_key(typed(c)));
    }
    let ids: Vec<String> = view(p).visible().iter().map(|r| r.id.clone()).collect();
    assert_eq!(ids, ["run-b2"]);
}

#[test]
fn a_filter_that_matches_nothing_says_so() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    p.handle_key(typed('/'));
    for c in "zzz".chars() {
        p.handle_key(typed(c));
    }
    assert!(screen(&mut p, 60, 26, t0).contains("no job or run matches the filter"));
}

#[test]
fn a_running_row_with_no_news_for_ten_minutes_is_stale() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    // Ten minutes and a bit after the last output of the job (30 s) and the activity of the run (the start).
    let late = t0 + Duration::from_mins(11);
    let text = screen_at(&mut p, 60, 26, late).join("\n");
    assert!(
        text.contains("stale"),
        "a running row past ten minutes is stale:\n{text}"
    );
    // Just under ten minutes, nothing is stale yet.
    let fresh = screen_at(&mut p, 60, 26, t0 + Duration::from_mins(9)).join("\n");
    assert!(!fresh.contains("stale"), "{fresh}");
}

#[test]
fn a_new_line_restarts_the_stale_count() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    let minutes = |m: u64| t0 + Duration::from_secs(m * 60);
    view(&mut p).job_progress("job-1a2b3c4d", "still going", minutes(10));
    let text = screen_at(&mut p, 60, 26, minutes(11)).join("\n");
    let job_line = text.lines().find(|l| l.contains("job-1a2b3c4d")).unwrap_or_default();
    assert!(!job_line.contains("stale"), "the job printed at minute 10: {job_line}");
}

#[test]
fn a_finished_row_is_never_stale() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    p.handle_key(typed('f'));
    let text = screen_at(&mut p, 60, 44, t0 + Duration::from_hours(1)).join("\n");
    let failed = text.lines().find(|l| l.contains("job-5e6f7a8b")).unwrap_or_default();
    assert!(!failed.contains("stale"), "{text}");
    assert!(text.contains("failed"), "{text}");
}

#[test]
fn the_badge_counts_running_rows_and_is_a_dot_when_none_runs() {
    let t0 = t0();
    let p = panel(fixture(t0));
    let v = p.view::<JobsView>().expect("view");
    assert_eq!(SideView::badge(v), Badge::Count(3), "one running job and two live runs");
    let mut done = JobsView::new();
    done.job_started("job-9", "true", None, t0);
    done.job_finished("job-9", false, false, Some(0), t0);
    assert_eq!(SideView::badge(&done), Badge::Dot);
}

#[test]
fn job_finished_reports_a_running_row_once_and_names_a_cancel() {
    let t0 = t0();
    let mut view = JobsView::new();
    view.job_started("job-1", "sleep 9", None, t0);
    assert!(view.job_finished("job-1", false, false, Some(0), t0));
    assert!(
        !view.job_finished("job-1", false, false, Some(0), t0),
        "a second end is no news"
    );
    view.job_started("job-2", "sleep 9", None, t0);
    assert!(view.job_finished("job-2", true, true, None, t0));
    assert_eq!(view.row("job-2").map(|r| r.state), Some(State::Cancelled));
    view.job_started("job-3", "make", None, t0);
    assert!(view.job_finished("job-3", true, false, Some(2), t0));
    assert_eq!(view.row("job-3").map(|r| r.state), Some(State::Failed));
}

#[test]
fn a_run_that_ends_marks_the_tab_once_and_a_run_seen_ended_does_not() {
    let t0 = t0();
    let mut view = JobsView::new();
    view.set_clock(t0, UNIX);
    let done = vec![node("run-z", "build", RunStatus::Done, "old work", "finished")];
    assert!(!view.set_runs(&done, t0), "a run first seen over is history");
    let running = vec![node("run-y", "build", RunStatus::Running, "new work", "compiling")];
    assert!(!view.set_runs(&running, t0));
    let ended = vec![node("run-y", "build", RunStatus::Failed, "new work", "boom")];
    assert!(view.set_runs(&ended, t0), "a running run that failed is news");
    assert!(!view.set_runs(&ended, t0));
}

#[test]
fn running_rows_do_not_repeat_the_elapsed_time_but_tick_once_a_second() {
    let t0 = t0();
    let mut view = fixture(t0);
    // The selected row is a finished one: its files are read once, in a thread, and not again. A read of the running
    // row's files would land whenever the thread ends, and that would count as a change of the tick.
    view.job_started("job-read", "true", None, t0);
    view.job_finished("job-read", false, false, Some(0), t0);
    view.select_row_id(Some("job-read".to_owned()));
    assert!(!view.tick(t0, true), "not a second yet");
    let asked = Instant::now();
    while !view.tick(t0, true) {
        assert!(
            asked.elapsed() < Duration::from_secs(10),
            "the selected row's files never landed"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(view.tick(t0 + Duration::from_secs(1), true));
    assert!(
        !view.tick(t0 + Duration::from_millis(1500), true),
        "at most once a second"
    );
    let wake = view.next_deadline(t0, true).expect("a wake");
    assert!(
        wake <= t0 + Duration::from_secs(2),
        "the elapsed refresh wakes by two seconds (the detail poll may wake sooner): {wake:?}"
    );
    let mut quiet = JobsView::new();
    quiet.job_started("job-1", "x", None, t0);
    quiet.job_finished("job-1", false, false, Some(0), t0);
    let later = t0 + Duration::from_mins(1);
    assert!(!quiet.tick(later, true), "nothing runs: no elapsed-time refresh");
    if let Some(wake) = quiet.next_deadline(later, true) {
        assert!(
            wake <= later + Duration::from_millis(50),
            "only the detail read wakes a finished row, not the one-second clock: {wake:?}"
        );
    }
}

#[test]
fn the_elapsed_time_of_a_job_is_drawn_from_the_frame_clock() {
    let t0 = t0();
    let mut view = JobsView::new();
    view.set_clock(t0, UNIX);
    view.job_started("job-7", "sleep 99", None, t0);
    let mut p = panel(view);
    let text = screen_at(&mut p, 60, 8, t0 + Duration::from_secs(95)).join("\n");
    assert!(
        text.contains("job-7 running 1m"),
        "95 s is one minute by the age format:\n{text}"
    );
}

#[test]
fn enter_toggles_the_detail_full_height_and_pgdn_scrolls_it() {
    let t0 = t0();
    let command = (0..30)
        .map(|i| format!("command-line-{i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut view = JobsView::new();
    view.set_clock(t0, UNIX);
    view.job_started("job-long", &command, None, t0);
    let mut p = panel(view);
    let split = screen(&mut p, 60, 26, t0);
    assert!(
        split.contains("command-line-00") && !split.contains("command-line-29"),
        "a command longer than the pane is read from its start:\n{split}"
    );
    assert!(split.contains("↓ more · pgdn"), "the pane says it goes on:\n{split}");
    assert!(p.handle_key(key(KeyCode::Enter)), "enter expands the detail");
    let full = screen(&mut p, 60, 26, t0);
    assert!(full.contains("command-line-00"), "{full}");
    assert!(!full.contains("command-line-29"), "the later lines are below:\n{full}");
    assert!(p.handle_key(key(KeyCode::PageDown)), "pgdn scrolls the detail");
    let scrolled = screen(&mut p, 60, 26, t0);
    assert!(!scrolled.contains("command-line-00"), "{scrolled}");
    assert!(p.handle_key(key(KeyCode::PageUp)), "pgup scrolls back");
    for _ in 0..8 {
        p.handle_key(key(KeyCode::PageDown));
        // Each key is followed by a frame, which sets the detail's last top line.
        screen(&mut p, 60, 26, t0);
    }
    let end = screen(&mut p, 60, 26, t0);
    assert!(end.contains("command-line-29"), "pgdn reaches the end:\n{end}");
    assert!(!end.contains("↓ more"), "nothing is left under it:\n{end}");
    assert!(p.handle_key(key(KeyCode::Enter)), "enter brings the split back");
    assert!(
        screen(&mut p, 60, 26, t0).contains("job-long running"),
        "the list row is back"
    );
}

#[test]
fn a_waiting_run_stays_on_screen_at_26_rows_beside_the_selected_detail() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    let text = screen(&mut p, 60, 26, t0);
    assert!(text.contains("run-b2"), "{text}");
    assert!(text.contains("asks: which branch?"), "{text}");
}

#[test]
fn a_click_on_a_row_selects_it() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    screen(&mut p, 60, 26, t0);
    // The rows follow the shell pane: row 1 of the list is found by its text on screen.
    let row = screen_at(&mut p, 60, 26, t0 + Duration::from_secs(95))
        .iter()
        .position(|line| line.contains("run-a1"))
        .expect("run-a1 is on screen");
    let outcome = p.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 40,
        row: u16::try_from(row).expect("a row"),
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(outcome, MouseOutcome::Consumed);
    assert_eq!(view(&mut p).selected_row().map(|r| r.id.clone()), Some("run-a1".into()));
}

#[test]
fn the_legend_names_the_keys_and_the_agents_tab_is_unchanged_beside_it() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    let text = screen(&mut p, 100, 26, t0);
    for key in ["enter detail", "o open", "c stop", "/ filter", "f finished"] {
        assert!(text.contains(key), "{key}: {text}");
    }
    let mut agents = AgentsView::new();
    agents.set_runs(
        &[
            node("run-d4", "explore", RunStatus::Running, "read the docs", "reading"),
            node("run-e5", "build", RunStatus::Done, "build it", "finished"),
        ],
        t0,
    );
    let mut both = SidePanel::new(
        vec![
            Box::new(agents) as Box<dyn SideView>,
            Box::new(fixture(t0)) as Box<dyn SideView>,
        ],
        true,
    );
    both.set_focused(true);
    let shown = screen(&mut both, 60, 26, t0);
    let header = shown.lines().next().expect("the header row");
    assert!(
        header.contains("Agents") && header.contains("1/2 running"),
        "the Agents header counts its own runs: {header:?}"
    );
    assert_eq!(both.view::<JobsView>().map(JobsView::running_count), Some(3));
}

#[test]
fn a_command_longer_than_64_kib_is_cut_and_says_so() {
    let t0 = t0();
    let mut view = JobsView::new();
    view.set_clock(t0, UNIX);
    let long = "x".repeat(100 * 1024);
    view.tool_started("call-long", "bash", &serde_json::json!({ "command": long }));
    view.job_started_from_call("job-long-cmd", "call-long", "receipt", None, t0);
    let row = view.row("job-long-cmd").expect("the row");
    assert!(
        row.command.len() <= COMMAND_BYTES + 64,
        "{} bytes kept",
        row.command.len()
    );
    assert!(
        row.command.ends_with("(command cut at 64 KiB)"),
        "{}",
        row.command.len()
    );
}

#[test]
fn a_turn_end_drops_the_commands_it_kept() {
    let t0 = t0();
    let mut view = JobsView::new();
    view.set_clock(t0, UNIX);
    view.tool_started("call-old", "bash", &serde_json::json!({ "command": "echo old" }));
    view.turn_ended();
    view.job_started_from_call("job-late", "call-old", "the receipt", None, t0);
    let row = view.row("job-late").expect("the row");
    assert_eq!((row.command.as_str(), row.title.as_str()), ("", "the receipt"));
}

proptest! {
    #![proptest_config(cases())]

    /// Hostile command, log tail and task text in the detail pane: every line wraps to the width, carries no
    /// control character and never panics.
    #[test]
    fn detail_lines_fit_the_width_whatever_the_text(
        command in hostile_text(),
        line in hostile_text(),
        width in 2u16..60,
    ) {
        let t0 = Instant::now();
        let mut view = JobsView::new();
        view.set_clock(t0, UNIX);
        view.job_started("job-h", &command, Some(PathBuf::from("/tmp/x/job-h.log")), t0);
        view.job_progress("job-h", &line, t0);
        let row = view.row("job-h").expect("the row");
        let files = detail::Files {
            log_tail: Some(line.clone()),
            ..detail::Files::default()
        };
        let theme = Theme::default();
        let head = detail::head_lines(row, None, 5000, false, usize::from(width), &theme);
        let body = detail::body_lines(row, Some(&files), None, usize::from(width), &theme);
        for rendered in head.iter().chain(body.iter()) {
            let text: String = rendered.spans.iter().map(|span| span.content.as_ref()).collect();
            prop_assert!(
                text::width(&text) <= usize::from(width),
                "line {text:?} is wider than {width} cells"
            );
            prop_assert!(!text.chars().any(char::is_control), "control character in {text:?}");
        }
    }

    /// Hostile command text, output lines and titles: every line of a row fits the width, from one cell to 60
    /// columns, carries no control character, and nothing panics.
    #[test]
    fn rows_fit_the_width_whatever_the_text(
        command in hostile_text(),
        line in hostile_text(),
        width in 2u16..60,
    ) {
        let t0 = Instant::now();
        let mut view = JobsView::new();
        view.set_clock(t0, UNIX);
        view.job_started("job-h", &command, Some(PathBuf::from("/tmp/x/job-h.log")), t0);
        view.job_progress("job-h", &line, t0);
        let now = t0 + Duration::from_secs(5);
        let theme = Theme::default();
        let cx = RenderCtx {
            theme: &theme,
            low_motion: true,
            now,
            icons: IconMode::Nerd,
        };
        for row in view.visible() {
            for line in view.lines(row, true, now, width, &cx) {
                let rendered: String = line.spans.iter().map(|span| span.content.as_ref()).collect();
                prop_assert!(
                    text::width(&rendered) <= usize::from(width),
                    "line {rendered:?} is wider than {width} cells"
                );
                prop_assert!(!rendered.chars().any(char::is_control), "control character in {rendered:?}");
            }
        }
    }
}

/// The header row of a panel with the Agents view first and the Jobs view after it (not current): the dot or count
/// the strip draws for the Jobs icon.
#[test]
fn the_strip_shows_the_running_count_and_the_unseen_dot_of_the_jobs_icon() {
    let t0 = t0();
    let mut both = SidePanel::new(
        vec![
            Box::new(AgentsView::new()) as Box<dyn SideView>,
            Box::new(fixture(t0)) as Box<dyn SideView>,
        ],
        true,
    );
    let header = screen_at(&mut both, 60, 4, t0).remove(0);
    assert!(
        header.contains("Jobs 3"),
        "the running count shows on the strip: {header}"
    );

    // Nothing running: the finished job leaves a dot only while the tab is unseen.
    let mut done = JobsView::new();
    done.job_started("job-9", "true", None, t0);
    done.job_finished("job-9", false, false, Some(0), t0);
    let mut both = SidePanel::new(
        vec![
            Box::new(AgentsView::new()) as Box<dyn SideView>,
            Box::new(done) as Box<dyn SideView>,
        ],
        true,
    );
    assert!(!screen_at(&mut both, 60, 4, t0).remove(0).contains('•'), "seen: no dot");
    both.mark_unseen("jobs");
    assert!(
        screen_at(&mut both, 60, 4, t0).remove(0).contains('•'),
        "unseen: the dot"
    );
    assert!(both.select("jobs"));
    assert!(
        !screen_at(&mut both, 60, 4, t0).remove(0).contains('•'),
        "shown: the dot is cleared"
    );
}

/// A run the registry stops listing (the session was cleared) leaves the tab, and a job stays until it is dismissed by
/// the session ending. Only running rows draw the column (`app/side.rs`), so an empty tab draws nothing.
#[test]
fn a_run_the_registry_drops_leaves_the_tab() {
    let t0 = t0();
    let mut view = JobsView::new();
    view.set_clock(t0, UNIX);
    view.set_runs(&[node("run-q", "explore", RunStatus::Running, "look", "reading")], t0);
    assert_eq!(view.rows().len(), 1);
    view.set_runs(&[], t0);
    assert!(view.is_empty(), "the cleared run is gone from the tab");
}

/// A running job shows its process id, and once it exited its exit code; a cancelled job shows neither.
#[test]
fn a_job_shows_its_pid_while_running_and_its_exit_code_when_done() {
    let t0 = t0();
    let mut view = JobsView::new();
    view.set_clock(t0, UNIX);
    view.job_started("job-p", "make", None, t0);
    view.job_pid("job-p", 4242);
    view.job_started("job-e", "make test", None, t0);
    view.job_pid("job-e", 4243);
    view.job_finished("job-e", true, false, Some(3), t0 + Duration::from_secs(2));
    view.job_started("job-c", "sleep 9", None, t0);
    view.job_pid("job-c", 4244);
    view.job_finished("job-c", true, true, None, t0 + Duration::from_secs(1));
    let mut p = panel(view);
    p.handle_key(typed('f'));
    let text = screen_at(&mut p, 60, 44, t0 + Duration::from_secs(5)).join("\n");
    assert!(text.contains("job-p running 5s pid 4242"), "{text}");
    assert!(text.contains("job-e failed 2s exit 3"), "{text}");
    assert!(
        text.contains("job-c cancelled 1s"),
        "a cancelled job has no exit code:\n{text}"
    );
    assert!(!text.contains("pid 4244"), "{text}");
}

/// A failure the tab has not been shown for is an alert: the strip shows the red dot ahead of the running count, and
/// the dot goes once the tab is shown.
#[test]
fn an_unseen_failure_wins_the_strip_then_the_count_returns_when_the_tab_is_shown() {
    let t0 = t0();
    let mut view = JobsView::new();
    view.set_clock(t0, UNIX);
    view.job_started("job-r", "sleep 99", None, t0);
    view.job_started("job-f", "make", None, t0);
    view.job_finished("job-f", true, false, Some(2), t0);
    let mut both = SidePanel::new(
        vec![
            Box::new(AgentsView::new()) as Box<dyn SideView>,
            Box::new(view) as Box<dyn SideView>,
        ],
        true,
    );
    both.mark_unseen("jobs");
    let header = screen_at(&mut both, 60, 4, t0).remove(0);
    assert!(header.contains("Jobs •"), "the red dot wins over the count: {header}");
    assert!(!header.contains("Jobs 1"), "{header}");
    assert!(both.select("jobs"));
    let header = screen_at(&mut both, 60, 4, t0).remove(0);
    assert!(header.contains("Jobs 1"), "shown: the count is back: {header}");
    assert!(!header.contains('•'), "shown: no dot: {header}");
}

/// A run that is restored at a session load starts its stale clock at the load, not at the activity it last showed
/// before the restart: it is not stale straight away, and goes stale ten minutes after the load.
#[test]
fn a_restored_run_starts_its_stale_clock_at_the_load() {
    let load = t0();
    let mut view = JobsView::new();
    view.set_clock(load, UNIX);
    // Started an hour before the load, last active then: its activity text is what it was.
    let mut restored = node("run-old", "explore", RunStatus::Running, "map", "reading src/old.rs");
    restored.started_ms = UNIX - 3_600_000;
    view.set_runs(&[restored], load);
    let mut p = panel(view);
    let early = screen_at(&mut p, 60, 26, load + Duration::from_mins(9)).join("\n");
    assert!(early.contains("run-old"), "the restored run is listed:\n{early}");
    assert!(!early.contains("stale"), "nine minutes after the load: {early}");
    let late = screen_at(&mut p, 60, 26, load + Duration::from_mins(11)).join("\n");
    assert!(late.contains("stale"), "eleven minutes after the load: {late}");
}

/// A job that runs with a process, its usage recorded as the sampler would give it.
fn running_with_usage(view: &mut JobsView, id: &str, started: Duration, usage: Usage, t0: Instant) {
    view.job_started(id, "make", None, t0 + started);
    view.job_pid(id, 4242);
    view.usage.record(vec![(id.to_owned(), usage)]);
}

fn usage(cpu_percent: f64, rss_bytes: u64, gpu_percent: f64) -> Usage {
    Usage {
        cpu_percent,
        rss_bytes,
        gpu_percent,
    }
}

/// The title line (the second line) of the row `id` in the rendered `rows`.
fn title_line_of<'a>(rows: &'a [String], id: &str) -> &'a str {
    let head = rows.iter().position(|r| r.contains(id)).expect("the row is drawn");
    &rows[head + 1]
}

#[test]
fn a_running_row_shows_its_tree_usage_at_the_right_of_its_title_at_each_width() {
    let t0 = t0();
    let mut view = JobsView::new();
    view.set_clock(t0, UNIX);
    running_with_usage(
        &mut view,
        "job-p",
        Duration::ZERO,
        usage(340.4, 2_254_857_830, 12.2),
        t0,
    );
    let mut p = panel(view);
    for (width, want) in [
        (60, "cpu 340% · 2.1G · gpu 12%"),
        (40, "cpu 340% · 2.1G · gpu 12%"),
        (28, "cpu 340%"),
    ] {
        let rows = screen_at(&mut p, width, 26, t0 + Duration::from_secs(5));
        let title = title_line_of(&rows, "job-p");
        assert!(title.trim_end().ends_with(want), "{width} columns: {title:?}");
        assert_eq!(
            title.chars().count(),
            usize::from(width),
            "the line fills the width: {title:?}"
        );
    }
    let narrow = screen_at(&mut p, 28, 26, t0 + Duration::from_secs(5)).join("\n");
    assert!(
        !narrow.contains("2.1G"),
        "the memory is left out at 28 columns:\n{narrow}"
    );
}

#[test]
fn a_finished_row_and_a_row_with_no_reading_show_no_usage() {
    let t0 = t0();
    let mut view = JobsView::new();
    view.set_clock(t0, UNIX);
    view.job_started("job-n", "make", None, t0);
    view.job_pid("job-n", 4243);
    view.job_started("job-f", "make test", None, t0);
    view.job_pid("job-f", 4244);
    view.usage.record(vec![("job-f".to_owned(), usage(90.0, 1 << 30, 0.0))]);
    view.job_finished("job-f", false, false, Some(0), t0 + Duration::from_secs(1));
    let mut p = panel(view);
    p.handle_key(typed('f'));
    let rows = screen_at(&mut p, 60, 44, t0 + Duration::from_secs(5));
    assert!(!title_line_of(&rows, "job-n").contains("cpu"), "no reading yet");
    assert!(
        !title_line_of(&rows, "job-f").contains("cpu"),
        "a finished row has no usage"
    );
}

#[test]
fn an_idle_tree_is_drawn_with_its_usage_too() {
    let t0 = t0();
    let mut view = JobsView::new();
    view.set_clock(t0, UNIX);
    running_with_usage(
        &mut view,
        "job-i",
        Duration::ZERO,
        usage(0.2, 340 * 1024 * 1024, 0.0),
        t0,
    );
    let mut p = panel(view);
    let rows = screen_at(&mut p, 60, 26, t0 + Duration::from_secs(5));
    assert!(
        title_line_of(&rows, "job-i").trim_end().ends_with("cpu 0% · 340M"),
        "{rows:?}"
    );
}

#[test]
fn t_cycles_the_order_start_cpu_memory_and_the_header_names_it() {
    let t0 = t0();
    let mut jobs = JobsView::new();
    jobs.set_clock(t0, UNIX);
    for (id, started) in [("job-a", 0), ("job-b", 1), ("job-c", 2)] {
        jobs.job_started(id, "make", None, t0 + Duration::from_secs(started));
        jobs.job_pid(id, 4242);
    }
    // One reading holds every row's usage: a new reading replaces the last one whole.
    jobs.usage.record(vec![
        ("job-a".to_owned(), usage(10.0, 3 << 30, 0.0)),
        ("job-b".to_owned(), usage(300.0, 1 << 30, 0.0)),
        ("job-c".to_owned(), usage(50.0, 2 << 30, 0.0)),
    ]);
    let mut p = panel(jobs);
    let order = |p: &mut SidePanel| -> Vec<String> { view(p).visible().iter().map(|r| r.id.clone()).collect() };
    assert_eq!(order(&mut p), ["job-c", "job-b", "job-a"], "newest first by default");
    p.handle_key(typed('t'));
    assert_eq!(order(&mut p), ["job-b", "job-c", "job-a"], "most cpu first");
    assert!(screen_at(&mut p, 60, 26, t0).join("\n").contains("by cpu"));
    p.handle_key(typed('t'));
    assert_eq!(order(&mut p), ["job-a", "job-c", "job-b"], "most memory first");
    assert!(screen_at(&mut p, 60, 26, t0).join("\n").contains("by memory"));
    p.handle_key(typed('t'));
    assert_eq!(order(&mut p), ["job-c", "job-b", "job-a"], "and back to the start time");
    let text = screen_at(&mut p, 60, 26, t0).join("\n");
    assert!(!text.contains("by cpu") && !text.contains("by memory"), "{text}");
}

#[test]
fn a_sorted_finished_row_stays_below_the_running_ones() {
    let t0 = t0();
    let mut jobs = JobsView::new();
    jobs.set_clock(t0, UNIX);
    running_with_usage(&mut jobs, "job-hot", Duration::ZERO, usage(900.0, 1, 0.0), t0);
    jobs.job_started("job-done", "make", None, t0);
    jobs.job_finished("job-done", false, false, Some(0), t0 + Duration::from_secs(1));
    // The finished row uses the most cpu, so the order by cpu alone would put it first.
    jobs.usage.record(vec![
        ("job-hot".to_owned(), usage(900.0, 1, 0.0)),
        ("job-done".to_owned(), usage(9000.0, 1, 0.0)),
    ]);
    let mut p = panel(jobs);
    p.handle_key(typed('f'));
    p.handle_key(typed('t'));
    let order: Vec<String> = view(&mut p).visible().iter().map(|r| r.id.clone()).collect();
    assert_eq!(order, ["job-hot", "job-done"]);
}

/// One row per state: a running job, a waiting run, a done job, a failed job, a cancelled job and a stopped run.
fn mark_fixture(t0: Instant) -> JobsView {
    let mut view = JobsView::new();
    view.set_clock(t0, UNIX);
    view.job_started("job-run", "make", None, t0);
    view.job_started("job-done", "make test", None, t0 + Duration::from_secs(1));
    view.job_finished("job-done", false, false, Some(0), t0 + Duration::from_secs(10));
    view.job_started("job-fail", "make lint", None, t0 + Duration::from_secs(2));
    view.job_finished("job-fail", true, false, Some(1), t0 + Duration::from_secs(11));
    view.job_started("job-cancel", "make docs", None, t0 + Duration::from_secs(3));
    view.job_finished("job-cancel", false, true, None, t0 + Duration::from_secs(12));
    let mut stopped = node("run-stop", "build", RunStatus::Stopped, "build it", "stopped");
    stopped.ended_ms = Some(UNIX - 60_000);
    let runs = vec![
        node("run-live", "explore", RunStatus::Running, "map the tree", "reading"),
        node("run-wait", "review", RunStatus::Waiting, "check", "asks: which?"),
        stopped,
    ];
    view.set_runs(&runs, t0);
    view
}

/// Each listed row's status mark as the screen draws it at `now`: the row's id, then the mark's glyph and its colour.
/// The mark is the two cells before the id (the selection bar and a gap come before the mark).
fn marks_at(p: &mut SidePanel, now: Instant) -> Vec<String> {
    let (width, height) = (60, 80);
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    p.render(area, &mut buf, &Theme::default(), now);
    (0..height)
        .filter_map(|y| {
            let cells: Vec<&str> = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            let line = cells.concat();
            let id = line
                .split_whitespace()
                .find(|word| word.starts_with("job-") || word.starts_with("run-"))?;
            let at = (0..cells.len()).find(|&x| cells[x..].concat().starts_with(id))?;
            // The detail pane also names the selected job; its lines have words before the id (`job job-…`), while a
            // list row's head line has only the selection bar and the mark before it.
            if cells[..at].concat().chars().any(char::is_alphabetic) {
                return None;
            }
            let mark = &buf[(u16::try_from(at.checked_sub(2)?).ok()?, y)];
            Some(format!("{id:<12} {} {:?} {:?}", mark.symbol(), mark.fg, mark.modifier))
        })
        .collect()
}

#[test]
fn the_status_marks_per_state_in_both_tiers_at_the_breath_ends() {
    let t0 = t0();
    let mut p = panel(mark_fixture(t0));
    // The panel's low motion is off here: the breath is what is under test.
    p.set_low_motion(false);
    view(&mut p).set_low_motion(false);
    assert!(p.handle_key(typed('f')), "f shows the finished rows");
    let mut lines: Vec<String> = Vec::new();
    // Every row has ended by 13 s; the breath is at its dim end at 19.2 s (12 periods) and at full half a period later.
    let base = motion::BREATH_PERIOD_MS * 12;
    for (tier, name) in [(IconMode::Unicode, "unicode"), (IconMode::Ascii, "ascii")] {
        view(&mut p).set_icon_mode(tier);
        for (phase, ms) in [("dim", base), ("full", base + motion::BREATH_PERIOD_MS / 2)] {
            lines.push(format!("{name} breath {phase}"));
            lines.extend(marks_at(&mut p, t0 + Duration::from_millis(ms)));
        }
    }
    insta::assert_snapshot!("job_marks_by_state", lines.join("\n"));
}

#[test]
fn a_running_mark_asks_for_frames_only_while_it_breathes() {
    let t0 = t0();
    let mut view = mark_fixture(t0);
    let frame = Some(t0 + Duration::from_millis(motion::FRAME_MS));
    assert_eq!(view.deadline_shown(t0, true), frame);
    assert!(view.tick_shown(t0, true));
    assert_eq!(
        view.deadline_shown(t0, false),
        None,
        "a tab that is not shown asks for nothing"
    );
    view.set_low_motion(true);
    assert_eq!(view.deadline_shown(t0, true), None, "low motion keeps the mark still");
    assert!(!view.tick_shown(t0, true));
    assert_eq!(
        JobsView::new().deadline_shown(t0, true),
        None,
        "no running row, no frames"
    );
}

#[test]
fn the_legend_names_only_the_keys_that_act_on_the_row_and_cuts_none() {
    let t0 = t0();
    let mut view = fixture(t0);
    view.selected = Some("job-1a2b3c4d".into());
    assert!(!view.legend(200).contains("s steer"), "a job takes no message");
    view.selected = Some("run-a1".into());
    assert!(view.legend(200).contains("s steer"), "{}", view.legend(200));
    view.selected = Some("run-b2".into());
    assert!(view.legend(200).contains("s reply"), "a waiting run is answered");
    view.show_finished = true;
    view.selected = Some("run-c3".into());
    let done = view.legend(200);
    assert!(!done.contains("c stop") && !done.contains("s steer"), "{done}");
    view.selected = Some("run-a1".into());
    let all = view.legend(200);
    for width in 12..=80 {
        let line = view.legend(width);
        assert!(line.chars().count() <= width, "{width}: {line}");
        assert!(
            line.split(" · ").all(|key| all.split(" · ").any(|whole| whole == key)),
            "{width}: {line}"
        );
    }
}

#[test]
fn a_paste_goes_into_the_filter_line_while_it_has_the_keys() {
    let t0 = t0();
    let mut p = panel(fixture(t0));
    assert!(p.handle_key(typed('/')));
    assert!(p.paste("cargo\r"), "the filter takes it");
    let text = screen(&mut p, 60, 26, t0);
    assert!(
        text.contains("filter: cargo") && !text.contains("map the panel tree"),
        "{text}"
    );
}

/// A run a subagent started is another process's: `x` and `s` on its row ask nothing, and the legend names the run that
/// can stop it (#101: `unknown run`).
#[test]
fn a_subagents_own_run_offers_no_stop_and_says_which_run_has_it() {
    let t0 = t0();
    let mut view = fixture(t0);
    let mut lead = node("run-lead", "lead", RunStatus::Running, "lead the area", "waiting");
    let mut worker = node("run-worker", "worker", RunStatus::Running, "edit one file", "editing");
    worker.parent = Some("run-lead".to_owned());
    lead.children = vec![worker];
    view.set_runs(&[lead], t0);
    view.selected = Some("run-worker".into());
    for key in ["c", "x", "s", "r"] {
        assert!(view.request_for(key), "{key} is the tab's key");
        assert!(view.request.is_none(), "{key} asks nothing");
    }
    let legend = view.legend(200);
    assert!(legend.contains("run-lead stops it"), "{legend}");
    assert!(!legend.contains("c stop") && !legend.contains("s steer"), "{legend}");
    view.selected = Some("run-lead".into());
    assert!(view.legend(200).contains("c stop"), "{}", view.legend(200));
    assert!(view.request_for("c"));
    assert!(matches!(view.request, Some(ViewRequest::StopRun { .. })));
}
