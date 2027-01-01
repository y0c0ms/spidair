//! Scenario group 5: a synthesized 50,000-entry session in the pty. Resuming it must reach the first frame within a generous
//! bound, paging to the top must show the first entry, paging to the bottom must show the last one, and the process must
//! not grow past a sane resident size. The fixture is built through the session API, so it is a file the app really reads.
//!
//! Unix only (pseudo-terminals). Slow: building 50k entries and paging through them takes tens of seconds (run with the
//! pty group).
#![cfg(unix)]
#![expect(clippy::expect_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use spidair_session::Session;
use spidair_testkit::mock_anthropic::Reply;
use spidair_types::{AssistantMessage, ContentBlock, Message, StopReason, TextContent, UserMessage};

use crate::interactive_pty::{Harness, MODEL, Term};

/// Entries in the fixture (user and assistant messages alternate).
const ENTRIES: usize = 50_000;
/// Time to the first frame of the resumed session, as the app reports it (`SPIDAIR_STARTUP_TRACE`, the `first_draw`
/// step, measured from the app's own start). The strict bar: the nightly job (`nightly.yml`, job `big-session-resume`) runs
/// this test alone on an uninstrumented release build, where a GitHub runner took 1.9 s (2026-12-14, 3 runs). The wall
/// clock is not used.
const FIRST_FRAME_BUDGET: Duration = Duration::from_secs(10);
/// Loose factor on the budget under the gate's coverage run (`gate.sh coverage` sets `SPIDAIR_COVERAGE_RUN`). It is a
/// hang and crash bound, not a performance bar: the gate runs this test beside the rest of the workspace on the same 4
/// CPUs, where it took 10.25 s (run 49255329141) and 11.27 s (run 49202743177) against the strict 10 s. Instrumentation
/// is not the cost (the same debug build under llvm-cov alone took 4.1 s, 3 runs). 2.5 x 10 s = 25 s is about twice the
/// worst of those.
const GATE_COVERAGE_BUDGET_FACTOR: f64 = 2.5;
/// How long the operator's desktop takes to start the app on a tiny session in a debug build (see the scale below).
const SEED_REFERENCE: Duration = Duration::from_millis(300);
/// Resident memory of the app after the resume, in kB (a 50k-entry transcript should sit far below this).
const RSS_BUDGET_KB: u64 = 1_500_000;
/// Page presses allowed while looking for the top or the bottom.
const MAX_PAGES: usize = 20_000;

/// The session file of the seeded run: the one file under the agent dir's sessions folder.
fn session_file(h: &Harness) -> PathBuf {
    let mut stack = vec![h.agent.join("sessions")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "jsonl") {
                return path;
            }
        }
    }
    panic!("no session file under {}", h.agent.display());
}

/// Appends [`ENTRIES`] messages to the seeded session: `entry N` prompts and `reply N` answers.
fn grow_session(path: &std::path::Path) {
    let mut session = Session::open(path).expect("the seeded session opens");
    for i in 0..ENTRIES / 2 {
        session
            .append_message(Message::User(UserMessage::new(format!("entry {}: a prompt", i * 2))))
            .expect("a prompt");
        let answer = AssistantMessage {
            content: vec![ContentBlock::Text(TextContent {
                text: format!("reply {}: an answer of a few words", i * 2 + 1),
                ..TextContent::default()
            })],
            provider: "anthropic".into(),
            model: MODEL.into(),
            stop_reason: StopReason::Stop,
            ..AssistantMessage::default()
        };
        session.append_message(Message::Assistant(answer)).expect("an answer");
    }
}

/// The app's resident memory in kB, read from `/proc/<pid>/status`.
fn rss_kb(term: &Term) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{}/status", term.pid()?)).ok()?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// Presses `key` until the screen shows `text` or the page budget is spent. True when it showed.
fn page_until(term: &mut Term, key: &[u8], text: &str) -> bool {
    for _ in 0..MAX_PAGES {
        if term.screen().contains(text) {
            return true;
        }
        term.send(key);
        thread::sleep(Duration::from_millis(2));
    }
    term.screen().contains(text)
}

/// The app's own time to its first frame, in microseconds from its start: the `first_draw` line of its startup trace.
fn first_draw_us(trace: &std::path::Path) -> Option<u64> {
    let text = std::fs::read_to_string(trace).ok()?;
    let line = text.lines().find(|l| l.ends_with(" first_draw"))?;
    line.split_whitespace().next()?.parse().ok()
}

#[test]
fn a_fifty_thousand_entry_session_resumes_and_pages_both_ways() {
    let h = Harness::new(vec![Reply::Text("seeded answer".into())]);
    // How long this machine takes to start the app and draw its first frame on a tiny session: the yardstick that
    // scales the first-frame budget below (node00win, a slower CPU, took 8.9 s of the 10 s in a debug build).
    let seed_started = Instant::now();
    let mut seed = h.spawn(&[]);
    seed.wait_for(MODEL);
    let seed_took = seed_started.elapsed();
    // The budget is for a machine that starts the seed in SEED_REFERENCE (the operator's desktop: 315 ms); a slower one
    // gets it scaled by how much slower it is, at most 6x (node00win: 593 ms, so about 20 s for a first frame that took
    // 9 s there). A fixed 10 s made the test fail on every machine but one. `SPIDAIR_FIRST_FRAME_STRICT` (set by the
    // nightly job) turns the scale and the coverage factor off: the flat FIRST_FRAME_BUDGET is the bar.
    let strict = std::env::var_os("SPIDAIR_FIRST_FRAME_STRICT").is_some();
    let scale = if strict {
        1.0
    } else {
        (seed_took.as_secs_f64() / SEED_REFERENCE.as_secs_f64()).clamp(1.0, 6.0)
    };
    let coverage = if !strict && std::env::var_os("SPIDAIR_COVERAGE_RUN").is_some() {
        GATE_COVERAGE_BUDGET_FACTOR
    } else {
        1.0
    };
    let first_frame_budget = FIRST_FRAME_BUDGET.mul_f64(scale * coverage);
    println!("seed startup {seed_took:?}: first-frame budget {first_frame_budget:?} (scale {scale:.2})");
    seed.type_line("seed the session");
    seed.wait_for("seeded answer");
    seed.quit();
    let path = session_file(&h);
    grow_session(&path);
    let bytes = std::fs::metadata(&path).unwrap().len();
    assert!(bytes > 1_000_000, "a session worth measuring: {bytes} bytes");

    // The big run's own trace: the path the caller set in `SPIDAIR_STARTUP_TRACE` (kept for measuring), else a file in
    // the agent dir. The seed run inherits the variable too, so the file is removed before the big run starts.
    let trace = std::env::var_os("SPIDAIR_STARTUP_TRACE").map_or_else(|| h.agent.join("startup.trace"), PathBuf::from);
    let _ = std::fs::remove_file(&trace);
    let start = Instant::now();
    let trace_path = trace.display().to_string();
    let mut term = h.spawn_with(&["-c"], &[("SPIDAIR_STARTUP_TRACE", trace_path.as_str())]);
    // The wall clock only bounds the wait (a hung app must still fail); the budget itself is checked against the app's
    // own `first_draw` trace below. A shared CI runner under coverage can be slow to spawn and read the 1 MB+ file for
    // reasons the app does not control, which failed this test once on 2026-12-13 with the trace never consulted.
    let wait_cap = (first_frame_budget * 4).max(Duration::from_secs(60));
    let deadline = start + wait_cap;
    while !term.screen().contains(&format!("reply {}", ENTRIES - 1)) {
        assert!(
            Instant::now() < deadline,
            "the first frame (the newest reply) was not drawn within {wait_cap:?} of wall clock:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(20));
    }
    let wall = start.elapsed();
    let first_frame =
        Duration::from_micros(first_draw_us(&trace).expect("the app's startup trace has its first_draw step"));
    println!("50k-entry session ({bytes} bytes): first frame after {first_frame:?} (wall {wall:?})");
    assert!(
        first_frame < first_frame_budget,
        "the app reached its first frame in {first_frame:?} (budget {first_frame_budget:?}):\n{}",
        std::fs::read_to_string(&trace).unwrap_or_default()
    );
    assert!(
        page_until(&mut term, b"\x1b[5~", "entry 0:"),
        "paging up never reached the first entry:\n{}",
        term.screen()
    );
    assert!(term.is_running(), "the app exited while paging up");
    assert!(
        page_until(&mut term, b"\x1b[6~", &format!("reply {}", ENTRIES - 1)),
        "paging down never reached the last entry:\n{}",
        term.screen()
    );
    assert!(term.is_running(), "the app exited while paging down");
    if let Some(kb) = rss_kb(&term) {
        assert!(
            kb < RSS_BUDGET_KB,
            "resident memory {kb} kB (budget {RSS_BUDGET_KB} kB)"
        );
    }
    let log = std::fs::read_to_string(h.agent.join("spidair.log")).unwrap_or_default();
    assert!(!log.contains("panicked"), "a panic in spidair.log:\n{log}");
    assert!(!term.raw().contains("panicked"), "a panic on the terminal");
    term.quit();
}
