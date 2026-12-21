#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "percentiles and per-frame averages: the counts are far below 2^52"
)]
#![allow(
    clippy::expect_used,
    reason = "a bench fixture that cannot be set up should stop the run"
)]

//! The side tabs' render bench and its guards.
//!
//! Every tab of the side panel has a fixture here: a large, realistic state (see each `*_fixture`). The ignored
//! `tab_render_bench` renders each tab 1000 times (`TAB_BENCH_FRAMES` to change it) at 60x50 and 40x30, and the whole app
//! frame at 120x50 with the tab shown and with the column hidden, and prints one `TABPERF` line per measurement:
//! `tools/tab-perf.py` reads them and checks them against `tools/budgets.toml [perf]`. Run it in release:
//! `cargo test --release -p spidair-tui --lib tab_render_bench -- --ignored --nocapture`.
//!
//! The counting allocator is this test binary's global allocator (the crate forbids `unsafe`, so the allocator comes
//! from `stats_alloc`); it passes every allocation through and only counts it.

use std::alloc::System;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_session::{InboxItem, Speaker, Thread, ThreadLine};
use spidair_subagents::{RunNode, RunStatus};
use spidair_todo::{TodoItem, TodoState, TodoStatus};
use spidair_types::ThinkingLevel;
use stats_alloc::{Region, StatsAlloc};

use crate::app::App;
use crate::panel::browser::BrowserView;
use crate::panel::changes::Baseline;
use crate::panel::git::repos::Sources;
use crate::panel::image::Caps;
use crate::panel::settings::PanelSettings;
use crate::panel::side::agents::AgentsView;
use crate::panel::side::bench_guard_tests::BENCH_TABS;
use crate::panel::side::browser::BrowserSide;
use crate::panel::side::diagrams::DiagramsView;
use crate::panel::side::files::FilesView;
use crate::panel::side::git::GitView;
use crate::panel::side::inbox::{InboxView, List};
use crate::panel::side::jobs::JobsView;
use crate::panel::side::notes::NotesView;
use crate::panel::side::settings::SettingsSide;
use crate::panel::side::todo::TodoView;
use crate::panel::side::{SidePanel, SideView};
use crate::panel::viewer::ViewerConfig;
use crate::prompt_frame::icons::IconMode;
use crate::theme::Theme;
use spidair_proctree::usage::Usage;
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message, StopReason, UserMessage};

#[global_allocator]
static GLOBAL: StatsAlloc<System> = StatsAlloc::system();

/// Frames rendered before the measured ones (the first frame of a tab pays for its caches).
const WARM_UP: usize = 50;
/// The screens the side panel is measured at, and the whole app frame's screen.
const PANEL_SIZES: [(u16, u16); 2] = [(60, 50), (40, 30)];
const APP_SIZE: (u16, u16) = (120, 50);
/// The unix time the jobs' clock is anchored at (ms).
const UNIX_MS: u64 = 1_800_000_000_000;

/// The tab's view in a panel of one, with its fixture loaded and its background reads settled (they are not part of a
/// frame's cost).
fn fixture(id: &str, now: Instant) -> SidePanel {
    let view: Box<dyn SideView> = match id {
        "agents" => Box::new(agents_fixture(now)),
        "diagrams" => Box::new(diagrams_fixture()),
        "browser" => Box::new(BrowserSide::new(BrowserView::with_caps(
            PanelSettings::default().images,
            Caps::default(),
        ))),
        "files" => Box::new(files_fixture(now)),
        "git" => Box::new(git_fixture(now)),
        "notes" => Box::new(notes_fixture(now)),
        "todo" => Box::new(todo_fixture()),
        "jobs" => Box::new(jobs_fixture(now)),
        "inbox" => Box::new(inbox_fixture()),
        "settings" => Box::new(settings_fixture()),
        other => panic!("no bench fixture for the side tab `{other}`: add one to perf_tests.rs"),
    };
    assert_eq!(view.id(), id, "the fixture for `{id}` is a different view");
    let mut panel = SidePanel::new(vec![view], true);
    assert!(panel.select(id), "`{id}` is in its panel");
    panel.set_focused(false);
    panel
}

/// 50 agent runs: 30 working, 10 waiting for a reply, 10 finished.
fn agents_fixture(now: Instant) -> AgentsView {
    let runs: Vec<RunNode> = (0..50)
        .map(|i| {
            let status = match i % 5 {
                0..=2 => RunStatus::Running,
                3 => RunStatus::Waiting,
                _ => RunStatus::Done,
            };
            run_node(
                &format!("run-{i:03}"),
                status,
                &format!("refactor module {i} and update its tests"),
            )
        })
        .collect();
    let mut view = AgentsView::new();
    view.set_runs(&runs, now);
    view
}

/// A flowchart of 120 nodes, opened as the newest diagram.
fn diagrams_fixture() -> DiagramsView {
    let mut text = String::from("```mermaid\nflowchart TD\n");
    for i in 0..120 {
        writeln!(text, "  n{i}[step {i}: build the module] --> n{}[check {i}]", i + 1)
            .expect("a string takes the text");
    }
    text.push_str("```\n");
    let mut view = DiagramsView::with_config(ViewerConfig::default());
    view.open_newest(&text, 60);
    assert!(view.count() > 0, "the mermaid fixture opens");
    view
}

/// A folder of 5000 files and 20 folders, shown in the Files tab.
fn files_fixture(now: Instant) -> FilesView {
    let root = leak_dir("tab-bench-files");
    for i in 0..5000 {
        fs::write(root.join(format!("file-{i:04}.txt")), "bench\n").expect("write");
    }
    for i in 0..20 {
        fs::create_dir_all(root.join(format!("folder-{i:02}"))).expect("mkdir");
    }
    let mut view = FilesView::new(PathBuf::new(), Baseline::default());
    assert!(view.go(&root), "the folder opens");
    settle(|| {
        view.tick(now, true);
        !view.loading() && !view.is_empty()
    });
    view
}

/// A repository with 500 commits and 200 changed files (the git tab's state in the bench).
fn git_fixture(now: Instant) -> GitView {
    let root = leak_dir("tab-bench-git");
    git(&root, &["init", "-q", "-b", "main"]);
    for i in 0..200 {
        fs::write(root.join(format!("module_{i:03}.rs")), "pub fn value() -> u32 { 0 }\n").expect("write");
    }
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "initial import"]);
    for i in 1..500 {
        git(&root, &["commit", "-q", "--allow-empty", "-m", &format!("commit {i}")]);
    }
    for i in 0..200 {
        fs::write(root.join(format!("module_{i:03}.rs")), "pub fn value() -> u32 { 1 }\n").expect("write");
    }
    let mut view = GitView::new();
    view.set_sources(Sources {
        file_dir: None,
        files_dir: None,
        session: root,
    });
    view.refresh();
    settle(|| {
        view.tick(now, true);
        view.count() == 200
    });
    view
}

/// A notes folder with 500 notes.
fn notes_fixture(now: Instant) -> NotesView {
    let dir = leak_dir("tab-bench-notes");
    for i in 0..500 {
        fs::write(
            dir.join(format!("note-{i:03}.md")),
            format!("# Note {i}\n\nA paragraph of the note with a few words in it.\n"),
        )
        .expect("write");
    }
    let mut view = NotesView::new();
    view.set_icon_mode(IconMode::Unicode);
    view.set_dir(dir);
    settle(|| {
        view.tick(now, true);
        view.count() == 500
    });
    view
}

/// 300 todo items, a third done.
fn todo_fixture() -> TodoView {
    let items = (1..=300)
        .map(|id| TodoItem {
            id,
            text: format!("item {id}: a step of the plan that the agent works through"),
            status: match id % 3 {
                0 => TodoStatus::Done,
                1 => TodoStatus::Pending,
                _ => TodoStatus::InProgress,
            },
        })
        .collect();
    let mut view = TodoView::default();
    view.set_state(TodoState { items, next_id: 301 });
    view
}

/// 50 jobs, all running, each with a usage reading; 10 runs beside them.
fn jobs_fixture(now: Instant) -> JobsView {
    let mut view = JobsView::new();
    view.set_clock(now, UNIX_MS);
    let mut readings = Vec::new();
    for i in 0..50 {
        let id = format!("job-{i:03}");
        view.job_started(&id, &format!("build target {i}"), None, now);
        view.job_progress(&id, "compiling crate 42 of 97", now);
        readings.push((
            id,
            Usage {
                cpu_percent: f64::from(i),
                rss_bytes: 1 << 26,
                gpu_percent: 0.0,
            },
        ));
    }
    view.record_usage(readings);
    let runs: Vec<RunNode> = (0..10)
        .map(|i| run_node(&format!("run-{i:02}"), RunStatus::Running, "a subagent task"))
        .collect();
    view.set_runs(&runs, now);
    view
}

/// The Settings tab over a session's row and forty harness toggles.
fn settings_fixture() -> SettingsSide {
    use crate::settings::{RowKind, SaveKey, SessionKey, SettingRow};
    let row = |id: String, save: SaveKey| SettingRow {
        section: crate::settings::Section::Harness,
        owner: None,
        label: format!("Setting {id}"),
        group: "Bench".into(),
        kind: RowKind::Toggle,
        value: serde_json::json!(true),
        help: "A bench row.".into(),
        warn: None,
        save: Some(save),
        id,
    };
    let mut rows = vec![row(
        "session.cacheRetention".into(),
        SaveKey::Session {
            key: SessionKey::CacheRetention,
        },
    )];
    rows.extend((0..40).map(|i| {
        row(
            format!("bench.{i}"),
            SaveKey::Setting {
                path: vec!["bench".into(), i.to_string()],
            },
        )
    }));
    let mut view = SettingsSide::new();
    view.set_rows(rows);
    view
}

/// 200 answer threads, half of them done, each with four lines of 300 characters.
fn inbox_fixture() -> InboxView {
    let day = 1_799_971_200_000u64;
    let body = "a long reply that wraps over several rows of the column, with some words to break on ".repeat(4);
    let items = (0..200u64)
        .map(|i| {
            let items = (0..4u64)
                .map(|j| ThreadLine {
                    from: if j % 2 == 0 { Speaker::You } else { Speaker::Me },
                    at: day + i * 60_000 + j * 1000,
                    source: None,
                    text: body.clone(),
                    explicit: false,
                })
                .collect();
            InboxItem::Thread(Thread {
                id: format!("thread-{i:03}"),
                items,
                done: i % 2 == 0,
            })
        })
        .collect();
    let mut view = InboxView::new();
    view.set_items(items, day + 21 * 3_600_000, 0);
    view.select_list(List::Answers);
    view
}

fn run_node(id: &str, status: RunStatus, task: &str) -> RunNode {
    RunNode {
        cost_usd: 0.0,
        subtree_tokens: 0,
        subtree_cost_usd: 0.0,
        allocation: None,
        pid: None,
        id: id.to_owned(),
        parent: None,
        agent: "worker".to_owned(),
        model: Some("anthropic/sonnet".to_owned()),
        thinking: Some(ThinkingLevel::High),
        task: task.to_owned(),
        status,
        depth: 0,
        cwd: PathBuf::from("/tmp"),
        worktree: None,
        output: PathBuf::from(format!("/tmp/out/{id}.md")),
        started_ms: UNIX_MS - 120_000,
        ended_ms: None,
        turns: 3,
        tool_calls: 7,
        tokens: 0,
        cache_read: 0,
        activity: "reading src/lib.rs".to_owned(),
        question: None,
        children: Vec::new(),
    }
}

/// A fresh folder for a fixture; the bench keeps it for the process (a fixture's files are read while it renders).
fn leak_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir");
    dir
}

/// Runs `git` in `root` with the environment git's hooks would leave behind removed (the crate's test rule).
fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_AUTHOR_NAME", "bench")
        .env("GIT_AUTHOR_EMAIL", "bench@example.com")
        .env("GIT_COMMITTER_NAME", "bench")
        .env("GIT_COMMITTER_EMAIL", "bench@example.com")
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} in {}", root.display());
}

/// Calls `step` (a tick of the view, which returns whether the fixture is loaded) until it says so, for at most 30 s:
/// the view's reads land on their own threads.
fn settle(mut step: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(30);
    while !step() {
        assert!(Instant::now() < until, "the fixture's reads land within 30 s");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// One measurement: the frame times in µs and the allocations of the whole run, per frame.
struct Stats {
    p50: f64,
    p99: f64,
    max: f64,
    allocs: f64,
}

fn measure(frames: usize, mut frame: impl FnMut()) -> Stats {
    for _ in 0..WARM_UP {
        frame();
    }
    let mut times = Vec::with_capacity(frames);
    let mut allocations = 0usize;
    for _ in 0..frames {
        let region = Region::new(&GLOBAL);
        let start = Instant::now();
        frame();
        let elapsed = start.elapsed();
        allocations += region.change().allocations;
        times.push(elapsed.as_secs_f64() * 1e6);
    }
    times.sort_by(f64::total_cmp);
    let at = |q: f64| times[((q * times.len() as f64).ceil() as usize).clamp(1, times.len()) - 1];
    Stats {
        p50: at(0.50),
        p99: at(0.99),
        max: *times.last().expect("frames"),
        allocs: allocations as f64 / frames as f64,
    }
}

fn frames_from_env() -> usize {
    std::env::var("TAB_BENCH_FRAMES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000)
}

/// The render bench. Prints `TABPERF render <tab> <WxH> p50_us= p99_us= max_us= allocs=` per tab and size, and
/// `TABPERF app <tab|hidden> 120x50 ...` for the whole app frame.
#[test]
#[ignore = "a release benchmark: tools/tab-perf.py render"]
fn tab_render_bench() {
    let frames = frames_from_env();
    let now = Instant::now();
    let theme = Theme::default();
    for id in BENCH_TABS {
        let mut panel = fixture(id, now);
        for (w, h) in PANEL_SIZES {
            let area = Rect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            let stats = measure(frames, || {
                buf.reset();
                panel.render(area, &mut buf, &theme, now);
            });
            print_line("render", id, (w, h), &stats);
        }
        // The whole app frame with the tab shown, then the same screen with the column hidden (drawn first, below).
        let mut app = App::new(theme.clone());
        app.load_history(history(100), now);
        *app.side_panel_for_bench() = panel;
        app.side_panel_for_bench().mark_asked();
        print_line("app", id, APP_SIZE, &app_frame(&mut app, frames));
    }
    let mut app = App::new(theme);
    app.load_history(history(100), now);
    print_line("app", "hidden", APP_SIZE, &app_frame(&mut app, frames));
}

fn app_frame(app: &mut App, frames: usize) -> Stats {
    let mut term = Terminal::new(TestBackend::new(APP_SIZE.0, APP_SIZE.1)).expect("terminal");
    measure(frames, || {
        term.draw(|f| app.draw(f)).expect("draw");
    })
}

fn print_line(kind: &str, tab: &str, (w, h): (u16, u16), s: &Stats) {
    println!(
        "TABPERF {kind} {tab} {w}x{h} p50_us={:.1} p99_us={:.1} max_us={:.1} allocs={:.1}",
        s.p50, s.p99, s.max, s.allocs
    );
}

/// A conversation of `turns` exchanges, for the transcript behind the side column.
fn history(turns: usize) -> Vec<AgentEvent> {
    (0..turns)
        .flat_map(|i| {
            let prompt = AgentEvent::MessageEnd {
                message: Box::new(Message::User(UserMessage::new(format!(
                    "question {i}: how does module {i} work?"
                )))),
            };
            let answer = AgentEvent::MessageEnd {
                message: Box::new(Message::Assistant(AssistantMessage {
                    content: vec![ContentBlock::text(
                        format!("Module {i} wraps the value and the tests check it. ").repeat(6),
                    )],
                    stop_reason: StopReason::Stop,
                    ..AssistantMessage::default()
                })),
            };
            [prompt, answer]
        })
        .collect()
}
