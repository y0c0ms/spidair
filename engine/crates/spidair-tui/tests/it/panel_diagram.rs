//! Mermaid fences in the panel: rendering the example kinds, label presence, placeholder, store and width gate.

use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use insta::assert_snapshot;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_tui::Theme;
use spidair_tui::panel::diagram::{
    Diagram, DiagramStore, Kind, PROMPT_HINT, fits, newest_mermaid, placeholder, render,
};
use spidair_tui::panel::side::diagrams::DiagramsView;
use spidair_tui::panel::side::{SidePanel, SideView};
use spidair_tui::panel::wheel::Wheel;

/// Each fixture with the labels its rendering must show (every word of every label must appear).
const FIXTURES: &[(&str, Kind, &[&str])] = &[
    (
        "real-01-flowchart-lr-pipeline.mmd",
        Kind::Flowchart,
        &[
            "Microphone",
            "Endpointer and early name check",
            "Whisper, via the model server",
            "Addressed by name?",
            "assistant name",
            "specialist name",
            "Front desk: LFM3-Omni",
            "Specialist: opencode agent",
            "Web search via SearXNG",
            "Terminal panes via herdr",
            "Speech out",
            "Approved folders only",
        ],
    ),
    (
        "real-02-sequence-kitbash.mmd",
        Kind::Sequence,
        &[
            "You",
            "Your agent",
            "Kitbash",
            "GitHub API",
            "Build me X",
            "kitbash(idea)",
            "rubric (never an answer)",
            "decomposes the idea, assigns verdicts,",
            "recalls candidate repos",
            "kitbash_verify(slate)",
            "GET /repos/{owner}/{name}, in parallel",
            "exists? archived? license? last commit?",
            "verified report + next_action",
            "the report, and only the report",
        ],
    ),
    (
        "real-03-flowchart-lr-stages-wide.mmd",
        Kind::Flowchart,
        &[
            "Stage One: Core Harness",
            "Stage Two: Windows",
            "Stage Three: Split UI",
            "Stage Four: Bench",
        ],
    ),
    ("real-04-graph-td-min.mmd", Kind::Flowchart, &[]),
    ("real-05-graph-td-min-b.mmd", Kind::Flowchart, &[]),
    (
        "syn-06-flowchart-td-decision.mmd",
        Kind::Flowchart,
        &[
            "Start run",
            "Lock file present?",
            "Wait 5s and retry",
            "Write lock file",
            "Run gate fast",
            "Exit 0?",
            "Commit and report",
            "Report failure",
            "Remove lock",
        ],
    ),
    (
        "syn-07-flowchart-td-subgraph.mmd",
        Kind::Flowchart,
        &[
            "spidair-types",
            "spidair-session",
            "spidair-tui",
            "Operator",
            "Session JSONL",
        ],
    ),
    (
        "syn-08-state-circuit-breaker.mmd",
        Kind::State,
        &[
            "CLOSED",
            "OPEN",
            "HALF_OPEN",
            "5 consecutive failures",
            "probe interval elapsed",
            "probe succeeds",
            "probe fails",
        ],
    ),
    (
        "syn-09-state-composite.mmd",
        Kind::State,
        &[
            "Idle",
            "Running",
            "Queued",
            "Active",
            "Done",
            "Failed",
            "slot free",
            "preempted",
            "finished",
            "error",
            "retry",
        ],
    ),
    (
        "syn-10-class-provider.mmd",
        Kind::Class,
        &[
            "Provider",
            "AnthropicProvider",
            "OpenAiProvider",
            "stream",
            "EventStream",
            "api_key",
        ],
    ),
    (
        "syn-11-class-tool.mmd",
        Kind::Class,
        &["Tool", "Agent", "ToolSchema", "ToolResult", "Message", "tools"],
    ),
    (
        "syn-12-sequence-alt-loop.mmd",
        Kind::Sequence,
        &[
            "Client",
            "Server",
            "Store",
            "POST /session",
            "every 2s",
            "poll events",
            "has events",
            "batch",
            "SSE batch",
            "empty",
            "heartbeat",
        ],
    ),
];

/// Known gaps of `mermaid-text` 0.58 (evaluation report, syn-08 and syn-09): the labels of the two back edges
/// (`HALF_OPEN --> CLOSED`, `HALF_OPEN --> OPEN`) are dropped, and a composite state's name is not drawn. The test
/// pins the gaps, so a renderer fix shows up as a failure of `known_lost_labels_are_still_lost`.
const KNOWN_LOST: &[(&str, &[&str])] = &[
    ("syn-08-state-circuit-breaker.mmd", &["probe succeeds", "probe fails"]),
    ("syn-09-state-composite.mmd", &["Running"]),
];

#[expect(clippy::expect_used, reason = "a missing fixture is a broken checkout")]
fn fixture(name: &str) -> String {
    let path: PathBuf = [
        &*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()),
        "tests",
        "fixtures",
        "mermaid",
        name,
    ]
    .iter()
    .collect();
    fs::read_to_string(path).expect("fixture exists")
}

/// The words of a label, without punctuation at their ends.
fn words(label: &str) -> impl Iterator<Item = &str> {
    label
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
        .filter(|w| !w.is_empty())
}

fn text(d: &Diagram) -> String {
    d.lines.join("\n")
}

/// The counter of the row over the tab with the header's meta, as one line: `item 1 of 2` and `100%` read `1/2 · 100%`.
fn counted(view: &DiagramsView) -> String {
    let meta = view.meta();
    if meta.is_empty() {
        return meta;
    }
    let (at, count) = view.items().unwrap_or((1, 1));
    format!("{at}/{count} · {meta}")
}

#[test]
fn every_fixture_renders_with_its_kind_and_labels() {
    for (name, kind, labels) in FIXTURES {
        let d = render(&fixture(name)).unwrap_or_else(|| panic!("{name} does not render"));
        assert_eq!(d.kind, *kind, "{name}: kind");
        assert!(d.height as usize == d.lines.len(), "{name}: height");
        assert!(d.width > 0, "{name}: width");
        let out = text(&d);
        let lost = KNOWN_LOST.iter().find(|(n, _)| n == name).map_or(&[][..], |(_, l)| *l);
        for label in labels.iter().filter(|l| !lost.contains(l)) {
            for word in words(label) {
                assert!(
                    out.contains(word),
                    "{name}: word {word:?} of label {label:?} missing from\n{out}"
                );
            }
        }
    }
}

#[test]
fn known_lost_labels_are_still_lost() {
    for (name, lost) in KNOWN_LOST {
        let out = text(&render(&fixture(name)).expect("renders"));
        for label in *lost {
            let last = label.split_whitespace().last().expect("label has words");
            assert!(
                !out.contains(last),
                "{name}: {label:?} now renders; drop it from KNOWN_LOST"
            );
        }
    }
}

#[test]
fn flowchart_title_is_first_node_label_and_others_use_header() {
    let d = render(&fixture("syn-06-flowchart-td-decision.mmd")).expect("renders");
    assert_eq!(d.title, "Start run");
    let d = render(&fixture("syn-08-state-circuit-breaker.mmd")).expect("renders");
    assert_eq!(d.title, "stateDiagram-v2");
    let d = render("graph TD; A-->B").expect("renders");
    assert_eq!(d.title, "graph TD; A-->B");
}

#[test]
fn placeholder_text_is_exact() {
    let d = render(&fixture("syn-06-flowchart-td-decision.mmd")).expect("renders");
    assert_eq!(
        placeholder(&d),
        "◆ diagram: Start run — in the side panel; click to reopen"
    );
}

#[test]
fn unsupported_or_empty_input_returns_none() {
    assert!(render("pie title Pets\n    \"Dogs\" : 386").is_none());
    assert!(render("erDiagram\n    A ||--o{ B : has").is_none());
    assert!(render("").is_none());
    assert!(render("   \n  ").is_none());
    assert!(render("this is not mermaid").is_none());
}

#[test]
fn fence_wider_than_the_column_is_not_fit() {
    let wide = render(&fixture("real-03-flowchart-lr-stages-wide.mmd")).expect("renders");
    assert!(wide.width > 80, "fixture is wider than 80 columns (got {})", wide.width);
    assert!(!fits(&wide, 80));
    assert!(fits(&wide, wide.width));
    let narrow = render(&fixture("syn-06-flowchart-td-decision.mmd")).expect("renders");
    assert!(fits(&narrow, 80));
}

#[test]
fn store_cycles_and_wraps() {
    let names = [
        "real-04-graph-td-min.mmd",
        "real-05-graph-td-min-b.mmd",
        "syn-10-class-provider.mmd",
    ];
    let mut store = DiagramStore::new();
    assert!(store.current().is_none());
    store.next();
    store.prev();
    assert!(store.current().is_none());
    for n in names {
        store.push(render(&fixture(n)).expect("renders"));
    }
    let kinds: Vec<Kind> = names
        .iter()
        .map(|n| render(&fixture(n)).expect("renders").kind)
        .collect();
    assert_eq!(store.current().map(|d| d.kind), Some(kinds[2]));
    store.next();
    assert_eq!(
        store.current().map(|d| d.lines.clone()),
        render(&fixture(names[0])).map(|d| d.lines)
    );
    store.prev();
    assert_eq!(store.current().map(|d| d.kind), Some(Kind::Class));
    store.prev();
    assert_eq!(
        store.current().map(|d| d.title.clone()),
        Some("graph TD; A-->C".to_owned())
    );
    store.close();
    assert_eq!(
        store.current().map(|d| d.title.clone()),
        Some("graph TD; A-->B".to_owned())
    );
    store.close();
    assert_eq!(store.current().map(|d| d.kind), Some(Kind::Class));
    store.close();
    assert!(store.current().is_none());
    store.close();
    assert!(store.current().is_none());
}

#[test]
fn prompt_hint_prefers_top_down_flowcharts() {
    assert!(PROMPT_HINT.contains("flowchart TD"));
}

/// Median render time of the largest fixture. The budget is 5 ms in release builds; debug builds get three times that,
/// so a render that became much slower still fails the normal test run.
#[test]
fn largest_fixture_renders_fast() {
    let mut largest = String::new();
    for (name, _, _) in FIXTURES {
        let src = fixture(name);
        if src.len() > largest.len() {
            largest = src;
        }
    }
    let mut times: Vec<f64> = (0..21)
        .map(|_| {
            let t = Instant::now();
            let d = render(&largest);
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            assert!(d.is_some());
            ms
        })
        .collect();
    times.sort_by(f64::total_cmp);
    let median = times[times.len() / 2];
    let budget = if cfg!(debug_assertions) { 15.0 } else { 5.0 };
    eprintln!("largest fixture render median: {median:.3} ms (budget {budget} ms)");
    assert!(median < budget, "median {median:.3} ms exceeds the {budget} ms budget");
}

// The Canvas tab: the view through the side panel. Newest first, Left/Right, each diagram's own scroll, the
// header's `n/m`, and the empty state. Sources are the fixtures above.

/// The widest diagram (in columns) `open_newest` accepts here: the fixtures are narrower than this.
const CAP: u16 = 200;

/// A side panel holding one Canvas view, focused or not as `focused` says. Low motion: switches are instant.
fn tab(focused: bool) -> SidePanel {
    let mut p = SidePanel::new(vec![Box::new(DiagramsView::default()) as Box<dyn SideView>], true);
    p.set_focused(focused);
    p
}

#[expect(
    clippy::expect_used,
    reason = "a panel built by this file always holds the Canvas view"
)]
fn view(p: &mut SidePanel) -> &mut DiagramsView {
    p.view_mut::<DiagramsView>().expect("the diagrams view")
}

/// Opens the fixture `name` as the newest diagram (the way a finished message opens one) and returns its id.
#[expect(clippy::expect_used, reason = "the fixtures are known to render")]
fn open(p: &mut SidePanel, name: &str) -> u64 {
    let fence = format!("```mermaid\n{}```\n", fixture(name));
    view(p).open_newest(&fence, CAP);
    view(p).current().expect("the fixture renders")
}

/// Draws the panel into a `width` x `height` area (the panel's own columns, divider included); the screen rows with
/// trailing blanks cut.
fn draw(p: &mut SidePanel, width: u16, height: u16) -> Vec<String> {
    let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
    p.render(
        Rect::new(0, 0, width, height),
        &mut buf,
        &Theme::default(),
        Instant::now(),
    );
    (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// The screen as one string, for a snapshot.
fn screen(rows: &[String]) -> String {
    rows.join("\n")
}

#[test]
fn one_diagram_snapshot_at_36_and_60_columns() {
    for total in [36, 60] {
        let mut p = tab(false);
        open(&mut p, "syn-06-flowchart-td-decision.mmd");
        let rows = draw(&mut p, total, 14);
        assert_snapshot!(format!("one_diagram_{total}"), screen(&rows));
    }
}

#[test]
fn two_diagrams_snapshot_at_36_and_60_columns() {
    for total in [36, 60] {
        let mut p = tab(false);
        open(&mut p, "syn-06-flowchart-td-decision.mmd");
        open(&mut p, "syn-07-flowchart-td-subgraph.mmd");
        let rows = draw(&mut p, total, 14);
        assert_snapshot!(format!("two_diagrams_{total}"), screen(&rows));
    }
}

#[test]
fn the_header_is_the_title_and_the_meta_is_the_newest_first_position() {
    let mut p = tab(false);
    open(&mut p, "syn-06-flowchart-td-decision.mmd");
    open(&mut p, "syn-07-flowchart-td-subgraph.mmd");
    let v = view(&mut p);
    assert_eq!(v.title(), "Canvas");
    assert_eq!(counted(v), "1/2 · 100%", "the newest is shown first");
    let rows = draw(&mut p, 60, 14);
    assert!(rows.iter().any(|r| r.contains("Canvas")), "the title row: {rows:#?}");
}

#[test]
fn empty_state_says_no_diagrams_yet_at_36_and_60_columns() {
    for total in [36, 60] {
        let mut p = tab(false);
        let rows = draw(&mut p, total, 6);
        assert!(
            rows.iter().any(|r| r.contains("no diagrams yet")),
            "{total}: the empty tab names what opens a diagram: {rows:#?}"
        );
        assert_eq!(counted(view(&mut p)), "", "no meta without diagrams");
        view(&mut p).on_key(key(KeyCode::Right));
        view(&mut p).on_key(key(KeyCode::Left));
        assert_eq!(view(&mut p).current(), None, "nothing to step to");
    }
}

#[test]
fn left_and_right_step_newest_first_and_wrap_while_focused() {
    let mut p = tab(true);
    let oldest = open(&mut p, "syn-06-flowchart-td-decision.mmd");
    let middle = open(&mut p, "syn-07-flowchart-td-subgraph.mmd");
    let newest = open(&mut p, "syn-08-state-circuit-breaker.mmd");
    draw(&mut p, 60, 14);
    assert_eq!(view(&mut p).current(), Some(newest));
    assert_eq!(counted(view(&mut p)), "1/3 · 100%");

    assert!(p.handle_key(key(KeyCode::Right)));
    assert_eq!(view(&mut p).current(), Some(middle), "Right = next (older)");
    assert_eq!(counted(view(&mut p)), "2/3 · 100%");
    assert!(p.handle_key(key(KeyCode::Right)));
    assert_eq!(view(&mut p).current(), Some(oldest));
    assert_eq!(counted(view(&mut p)), "3/3 · 100%");
    assert!(p.handle_key(key(KeyCode::Right)));
    assert_eq!(
        view(&mut p).current(),
        Some(newest),
        "Right past the oldest wraps to the newest"
    );

    assert!(p.handle_key(key(KeyCode::Left)));
    assert_eq!(
        view(&mut p).current(),
        Some(oldest),
        "Left past the newest wraps to the oldest"
    );
    assert!(p.handle_key(key(KeyCode::Left)));
    assert_eq!(view(&mut p).current(), Some(middle));
}

#[test]
fn left_and_right_do_nothing_while_the_panel_is_not_focused() {
    let mut p = tab(false);
    let first = open(&mut p, "syn-06-flowchart-td-decision.mmd");
    open(&mut p, "syn-07-flowchart-td-subgraph.mmd");
    assert!(
        !p.handle_key(key(KeyCode::Right)),
        "not focused: the key is the transcript's"
    );
    assert!(!p.handle_key(key(KeyCode::Left)));
    assert_ne!(view(&mut p).current(), Some(first));
}

#[test]
fn each_diagram_keeps_its_own_scroll_across_steps() {
    let mut p = tab(true);
    let tall = open(&mut p, "syn-07-flowchart-td-subgraph.mmd");
    open(&mut p, "syn-06-flowchart-td-decision.mmd");
    // A short panel, so the diagrams scroll.
    draw(&mut p, 60, 4);
    assert!(p.handle_key(key(KeyCode::Right)));
    assert_eq!(view(&mut p).current(), Some(tall));
    assert!(p.handle_key(key(KeyCode::Down)));
    assert!(p.handle_key(key(KeyCode::Down)));
    draw(&mut p, 60, 4);
    assert_eq!(view(&mut p).viewer().scroll(), 2);

    assert!(p.handle_key(key(KeyCode::Left)));
    draw(&mut p, 60, 4);
    assert_eq!(
        view(&mut p).viewer().scroll(),
        0,
        "the other diagram starts at its own top"
    );
    assert!(p.handle_key(key(KeyCode::Right)));
    draw(&mut p, 60, 4);
    assert_eq!(
        view(&mut p).viewer().scroll(),
        2,
        "back on the tall one, its scroll is kept"
    );
}

#[test]
fn a_diagram_opened_before_is_selected_again_at_its_scroll() {
    let mut p = tab(false);
    let a = open(&mut p, "syn-07-flowchart-td-subgraph.mmd");
    draw(&mut p, 60, 4);
    view(&mut p).viewer_mut().scroll_by(1);
    open(&mut p, "syn-06-flowchart-td-decision.mmd");
    assert!(view(&mut p).select(a), "an opened diagram can be selected");
    draw(&mut p, 60, 4);
    assert_eq!(view(&mut p).viewer().scroll(), 1);
    assert_eq!(counted(view(&mut p)), "2/2 · 100%");
}

// ---- horizontal scroll (#30) ----

/// A left-to-right flowchart far wider than a 40-column panel.
const WIDE_SRC: &str = "```mermaid\nflowchart LR\n  A[Ingest the raw events] --> B[Normalise each record] --> C[Write to the store] --> D[Notify the subscribers]\n```\n";

/// Opens `WIDE_SRC` as the newest diagram and returns its id.
#[expect(clippy::expect_used, reason = "the fixture renders")]
fn open_wide(p: &mut SidePanel) -> u64 {
    view(p).open_newest(WIDE_SRC, 400);
    view(p).current().expect("the wide diagram renders")
}

fn shifted(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::SHIFT)
}

fn wheel(kind: MouseEventKind, modifiers: KeyModifiers) -> MouseEvent {
    MouseEvent {
        kind,
        column: 5,
        row: 3,
        modifiers,
    }
}

fn hscroll(p: &mut SidePanel) -> usize {
    view(p).viewer().hscroll()
}

/// The hint row of a 14-row draw: the last body row (0 header, 1 rule, 2..=11 body, 12 rule, 13 key hint).
fn hint_row(rows: &[String]) -> &str {
    rows.get(11).map_or("", String::as_str)
}

#[test]
fn wide_diagram_snapshot_at_offset_0_and_scrolled() {
    let mut p = tab(true);
    open_wide(&mut p);
    assert_snapshot!("wide_diagram_offset_0", screen(&draw(&mut p, 40, 14)));
    for _ in 0..3 {
        assert!(p.handle_key(shifted(KeyCode::Right)));
    }
    assert_eq!(hscroll(&mut p), 12);
    assert_snapshot!("wide_diagram_scrolled", screen(&draw(&mut p, 40, 14)));
}

#[test]
fn horizontal_offset_is_clamped_to_the_widest_row_and_to_zero() {
    let mut p = tab(true);
    open_wide(&mut p);
    draw(&mut p, 40, 14);
    let widest = usize::from(view(&mut p).viewer().diagram().map(|d| d.width).unwrap_or_default());
    p.handle_key(shifted(KeyCode::Left));
    assert_eq!(hscroll(&mut p), 0, "left at the left edge stays");
    for _ in 0..200 {
        p.handle_key(shifted(KeyCode::Right));
    }
    // The panel's body is the width less the divider column.
    assert_eq!(
        hscroll(&mut p),
        widest - 38,
        "stops with the widest row's end at the right edge: the body is 40 columns less the divider's two"
    );
    let rows = draw(&mut p, 40, 14);
    assert!(rows.iter().any(|r| r.contains("subscribers │")), "{rows:#?}");
    for _ in 0..200 {
        p.handle_key(shifted(KeyCode::Left));
    }
    assert_eq!(hscroll(&mut p), 0);
    // Vertical clamp still holds on a short panel.
    let mut q = tab(true);
    open(&mut q, "syn-07-flowchart-td-subgraph.mmd");
    draw(&mut q, 60, 4);
    for _ in 0..200 {
        q.handle_key(key(KeyCode::Down));
    }
    let bottom = view(&mut q).viewer().scroll();
    q.handle_key(key(KeyCode::Down));
    assert_eq!(view(&mut q).viewer().scroll(), bottom);
}

#[test]
fn shift_arrows_and_h_l_scroll_and_plain_arrows_still_switch() {
    let mut p = tab(true);
    let wide = open_wide(&mut p);
    let other = open(&mut p, "syn-06-flowchart-td-decision.mmd");
    assert!(p.handle_key(key(KeyCode::Right)), "plain right switches");
    assert_eq!(view(&mut p).current(), Some(wide));
    draw(&mut p, 40, 14);
    assert!(p.handle_key(shifted(KeyCode::Right)));
    assert_eq!(hscroll(&mut p), 4);
    assert_eq!(view(&mut p).current(), Some(wide), "shift+right does not switch");
    assert!(p.handle_key(key(KeyCode::Char('l'))));
    assert_eq!(hscroll(&mut p), 8);
    assert!(p.handle_key(key(KeyCode::Char('h'))));
    assert_eq!(hscroll(&mut p), 4);
    assert!(p.handle_key(shifted(KeyCode::Left)));
    assert_eq!(hscroll(&mut p), 0);
    assert_eq!(view(&mut p).current(), Some(wide), "shift+left does not switch");
    assert!(p.handle_key(key(KeyCode::Left)));
    assert_eq!(view(&mut p).current(), Some(other), "plain left switches");
}

#[test]
fn horizontal_wheel_and_shift_wheel_scroll_sideways_and_the_plain_wheel_stays_vertical() {
    let mut p = tab(true);
    open_wide(&mut p);
    draw(&mut p, 40, 14);
    let area = Rect::new(0, 0, 40, 10);
    let none = KeyModifiers::NONE;
    let v = view(&mut p);
    assert!(v.on_mouse(wheel(MouseEventKind::ScrollRight, none), area, Wheel::default()));
    assert_eq!(v.viewer().hscroll(), 4);
    assert!(v.on_mouse(
        wheel(MouseEventKind::ScrollDown, KeyModifiers::SHIFT),
        area,
        Wheel::default()
    ));
    assert_eq!(v.viewer().hscroll(), 8);
    assert!(v.on_mouse(
        wheel(MouseEventKind::ScrollUp, KeyModifiers::SHIFT),
        area,
        Wheel::default()
    ));
    assert_eq!(v.viewer().hscroll(), 4);
    assert!(v.on_mouse(wheel(MouseEventKind::ScrollLeft, none), area, Wheel::default()));
    assert_eq!(v.viewer().hscroll(), 0);
    assert!(v.on_mouse(wheel(MouseEventKind::ScrollDown, none), area, Wheel::default()));
    assert_eq!(v.viewer().hscroll(), 0, "the plain wheel is vertical");
    // The wide chart is too short to scroll down, so a tall one shows that the plain wheel moves the rows.
    open(&mut p, "syn-06-flowchart-td-decision.mmd");
    draw(&mut p, 40, 14);
    let v = view(&mut p);
    assert_eq!(v.viewer().scroll(), 0);
    assert!(v.on_mouse(wheel(MouseEventKind::ScrollDown, none), area, Wheel::default()));
    assert!(v.viewer().scroll() > 0, "the plain wheel scrolls down");
    assert_eq!(v.viewer().hscroll(), 0, "and not sideways");
}

#[test]
fn each_diagram_keeps_its_own_horizontal_offset() {
    let mut p = tab(true);
    let wide = open_wide(&mut p);
    draw(&mut p, 40, 14);
    p.handle_key(shifted(KeyCode::Right));
    p.handle_key(shifted(KeyCode::Right));
    assert_eq!(hscroll(&mut p), 8);
    open(&mut p, "syn-06-flowchart-td-decision.mmd");
    draw(&mut p, 40, 14);
    assert_eq!(hscroll(&mut p), 0, "a new diagram starts at column 0");
    assert!(view(&mut p).select(wide));
    draw(&mut p, 40, 14);
    assert_eq!(hscroll(&mut p), 8, "back on the wide one, its offset is kept");
}

#[test]
fn markers_show_only_when_columns_are_hidden() {
    let mut p = tab(true);
    open_wide(&mut p);
    let rows = draw(&mut p, 40, 14);
    let at_zero = hint_row(&rows).to_owned();
    assert!(at_zero.ends_with('▸') && !at_zero.contains('◂'), "{at_zero:?}");
    assert!(at_zero.contains("ctrl+drag"), "{at_zero:?}");
    p.handle_key(shifted(KeyCode::Right));
    let rows = draw(&mut p, 40, 14);
    let mid = hint_row(&rows).to_owned();
    assert!(mid.ends_with("◂▸"), "both ends hidden: {mid:?}");
    for _ in 0..200 {
        p.handle_key(shifted(KeyCode::Right));
    }
    let rows = draw(&mut p, 40, 14);
    let end = hint_row(&rows).to_owned();
    assert!(end.ends_with('◂') && !end.contains('▸'), "{end:?}");
    // A diagram that fits shows no marker and no scroll keys in the hint.
    let mut q = tab(true);
    open(&mut q, "syn-06-flowchart-td-decision.mmd");
    let rows = draw(&mut q, 60, 14);
    let fit = hint_row(&rows);
    assert!(
        !fit.contains('◂') && !fit.contains('▸') && !fit.contains("h/l"),
        "{fit:?}"
    );
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn shown_width(p: &mut SidePanel) -> u16 {
    view(p).viewer().diagram().map_or(0, |d| d.width)
}

/// The shown chart's `(width, height)` in cells.
fn shown_size(p: &mut SidePanel) -> (u16, u16) {
    view(p).viewer().diagram().map_or((0, 0), |d| (d.width, d.height))
}

#[test]
fn zoom_lays_a_flowchart_out_wider_and_each_diagram_keeps_its_level() {
    let mut p = tab(true);
    let a = open(&mut p, "syn-06-flowchart-td-decision.mmd");
    let (w_100, h_100) = shown_size(&mut p);
    assert!(view(&mut p).on_key(ctrl('=')), "the tab takes the zoom key");
    let (w_125, h_125) = shown_size(&mut p);
    // A top-down chart grows both ways: its layer gap is vertical and its node gap horizontal.
    assert!(
        h_125 > h_100,
        "zoomed in, the chart is laid out taller: {h_100} -> {h_125} rows"
    );
    assert!(w_125 > w_100, "and wider too: {w_100} -> {w_125} columns");
    assert_eq!(counted(view(&mut p)), "1/1 · 125%");

    open(&mut p, "syn-07-flowchart-td-subgraph.mmd");
    assert_eq!(
        counted(view(&mut p)),
        "1/2 · 100%",
        "a new diagram starts at 100 percent"
    );

    assert!(view(&mut p).select(a));
    assert_eq!(shown_size(&mut p), (w_125, h_125), "the first diagram keeps its level");
    assert_eq!(counted(view(&mut p)), "2/2 · 125%");
}

#[test]
fn zoom_out_narrows_a_flowchart_and_reset_returns_to_natural_width() {
    let mut p = tab(true);
    open(&mut p, "real-01-flowchart-lr-pipeline.mmd");
    let at_100 = shown_width(&mut p);
    assert!(view(&mut p).on_key(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE)));
    assert!(shown_width(&mut p) < at_100, "zoomed out, the chart is narrower");
    assert_eq!(counted(view(&mut p)), "1/1 · 75%");
    assert!(view(&mut p).on_key(ctrl('0')));
    assert_eq!(shown_width(&mut p), at_100, "ctrl+0 is the natural layout again");
    assert_eq!(counted(view(&mut p)), "1/1 · 100%");
}

#[test]
fn a_sequence_diagram_keeps_its_fixed_layout_at_any_level() {
    let mut p = tab(true);
    open(&mut p, "real-02-sequence-kitbash.mmd");
    let at_100 = shown_width(&mut p);
    assert!(view(&mut p).on_key(ctrl('=')));
    assert_eq!(shown_width(&mut p), at_100, "a sequence diagram has no gaps to scale");
    assert_eq!(counted(view(&mut p)), "1/1 · 125%", "the level is still shown");
}

#[test]
fn zoom_keys_are_not_scrolls_and_arrows_still_step_between_entries() {
    let mut p = tab(true);
    let a = open(&mut p, "syn-06-flowchart-td-decision.mmd");
    open(&mut p, "syn-07-flowchart-td-subgraph.mmd");
    assert!(view(&mut p).on_key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE)));
    assert_eq!(counted(view(&mut p)), "1/2 · 125%", "plus zooms in");
    assert_eq!(view(&mut p).viewer().scroll(), 0, "plus zooms, it does not scroll");
    assert!(view(&mut p).on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)));
    assert_eq!(view(&mut p).current(), Some(a), "right still steps to the older entry");
    assert_eq!(
        counted(view(&mut p)),
        "2/2 · 100%",
        "the older entry shows its own level"
    );
}

#[test]
fn the_diagram_hint_names_only_keys_the_tab_takes() {
    let mut p = tab(false);
    open(&mut p, "syn-06-flowchart-td-decision.mmd");
    let rows = draw(&mut p, 100, 14);
    let hint = hint_row(&rows);
    assert!(hint.contains("ctrl+drag pans"), "{hint:?}");
    assert!(
        !hint.contains("full screen") && !hint.contains("enter"),
        "the tab has no full screen: {hint:?}"
    );
    let mut wide = tab(false);
    open_wide(&mut wide);
    let rows = draw(&mut wide, 100, 14);
    let hint = hint_row(&rows);
    assert!(hint.contains("h/l scroll"), "{hint:?}");
    assert!(
        !hint.contains("full screen") && !hint.contains("enter"),
        "the wide hint names no missing full screen either: {hint:?}"
    );
}

#[test]
fn a_closing_fence_line_takes_up_to_three_spaces_and_no_tab() {
    assert_eq!(
        newest_mermaid("```mermaid\nflowchart TD\n\t```\n"),
        None,
        "a tab is not indentation, so the fence stays open"
    );
    assert_eq!(
        newest_mermaid("```mermaid\nflowchart TD\n    ```\n"),
        None,
        "four spaces is not a closing fence line"
    );
    assert_eq!(
        newest_mermaid("```mermaid\nflowchart TD\n```\t\n"),
        None,
        "only spaces may follow the closing fence"
    );
    assert_eq!(
        newest_mermaid("```mermaid\nflowchart TD\n   ```   \n").as_deref(),
        Some("flowchart TD\n"),
        "three spaces before and spaces after are a closing fence"
    );
}
