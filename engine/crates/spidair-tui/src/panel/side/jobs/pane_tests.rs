//! Tests of the detail pane's place, size, scrolling and keys: the split of the area under the shell, the lines a pane of
//! a given size draws, the command pinned over its log, the wheel, and the chords the rows leave alone.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::detail::Files;
use super::*;

const UNIX: u64 = 10_000_000;

fn view(start: Instant) -> JobsView {
    let mut view = JobsView::new();
    view.set_clock(start, UNIX);
    view.shell = PanelTerminal::new("sh".to_owned(), PathBuf::from("/work"));
    view
}

fn log(lines: usize) -> Files {
    Files {
        log_tail: Some((0..lines).map(|i| format!("log-{i:02}")).collect::<Vec<_>>().join("\n")),
        ..Files::default()
    }
}

/// Draws the detail pane of the selected row into `rect` of a larger buffer, and returns the rows of the buffer.
fn pane(view: &mut JobsView, rect: Rect, full: bool, now: Instant) -> Vec<String> {
    let area = Rect::new(0, 0, rect.right() + 2, rect.bottom() + 2);
    let mut buf = Buffer::empty(area);
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        now,
        low_motion: true,
        icons: IconMode::Unicode,
    };
    let order = view.visible_indices();
    let row = &view.rows[order[view.selected_index(&order)]];
    let draw = DetailPane {
        row,
        rect,
        full,
        elapsed_ms: 0,
        stale: false,
    };
    draw_detail(&mut view.detail_scroll, &mut view.detail, &draw, &mut buf, &cx);
    (0..area.height)
        .map(|y| {
            let line: String = (0..area.width).map(|x| buf[(x, y)].symbol()).collect();
            line.trim_end().to_owned()
        })
        .collect()
}

/// The text of `rect`'s rows of a buffer drawn by [`pane`] (the rect starts at column 0).
fn rows_of(screen: &[String], rect: Rect) -> Vec<&str> {
    screen[usize::from(rect.y)..usize::from(rect.bottom())]
        .iter()
        .map(String::as_str)
        .collect()
}

/// One job running `ls` with `lines` lines of log. Its pane is: 2 lines of head, 3 of command and heading, the log.
fn one_job(start: Instant, lines: usize) -> JobsView {
    let mut view = view(start);
    view.job_started("job-a", "ls", None, start);
    view.detail.show("job-a", State::Running, log(lines));
    view
}

#[test]
fn the_area_under_the_shell_is_split_into_list_detail_and_legend() {
    let at = |y: u16, height: u16| Rect::new(0, y, 40, height);
    // (area height, full, rows) -> (list height, detail (y, height), legend y)
    let cases = [
        ((20, false, 2), (6, Some((6, 13)), Some(19))),
        // The rows leave the detail exactly its minimum.
        ((20, false, 5), (15, Some((15, 4)), Some(19))),
        // One row more and the list takes everything.
        ((21, false, 6), (20, None, Some(20))),
        ((20, false, 0), (19, None, Some(19))),
        ((20, true, 2), (0, Some((0, 19)), Some(19))),
        ((0, false, 2), (0, None, None)),
        ((3, false, 2), (3, None, None)),
        ((4, false, 1), (3, None, Some(3))),
    ];
    for ((height, full, rows), (list, detail, legend)) in cases {
        let layout = split_rows(at(0, height), full, rows);
        let case = format!("height {height}, full {full}, rows {rows}");
        assert_eq!(layout.list, at(0, list), "{case}: list");
        assert_eq!(layout.detail, detail.map(|(y, h)| at(y, h)), "{case}: detail");
        assert_eq!(layout.legend, legend.map(|y| at(y, 1)), "{case}: legend");
    }
}

#[test]
fn a_split_pane_has_its_rule_and_keeps_inside_its_rectangle_and_a_full_one_has_none() {
    let start = Instant::now();
    let mut view = one_job(start, 20);
    let rect = Rect::new(0, 2, 30, 10);
    let split = pane(&mut view, rect, false, start);
    let rows = rows_of(&split, rect);
    assert_eq!(rows[0], format!("─ detail {}", "─".repeat(21)));
    assert_eq!(rows[1], "job job-a");
    assert!(split[..2].iter().all(String::is_empty), "nothing above: {split:?}");
    assert!(split[12..].iter().all(String::is_empty), "nothing below: {split:?}");
    let full = pane(&mut view, rect, true, start);
    assert_eq!(rows_of(&full, rect)[0], "job job-a");
    // A rule narrower than its label is cut, not grown.
    assert_eq!(detail_rule(4), "─ detail ");
}

#[test]
fn a_pane_of_one_or_two_lines_draws_what_fits() {
    let start = Instant::now();
    let mut view = one_job(start, 20);
    let one = Rect::new(0, 0, 30, 1);
    assert_eq!(
        pane(&mut view, one, false, start)[0],
        "",
        "no room for rule and content"
    );
    let narrow = Rect::new(0, 0, 0, 5);
    assert!(pane(&mut view, narrow, false, start).iter().all(String::is_empty));
    let two = Rect::new(0, 0, 30, 2);
    let drawn = pane(&mut view, two, false, start);
    assert!(drawn[0].starts_with("─ detail"), "{drawn:?}");
    assert_eq!(drawn[1], "job job-a", "one line of content is the content, not `more`");
    assert_eq!(pane(&mut view, one, true, start)[0], "job job-a");
    // A pane with no line at all draws nothing and keeps the pane usable afterwards.
    let none = Rect::new(0, 0, 30, 0);
    assert!(pane(&mut view, none, true, start).iter().all(String::is_empty));
    assert_eq!(pane(&mut view, two, true, start)[0], "job job-a");
}

#[test]
fn the_command_is_pinned_over_the_followed_log_only_with_three_log_lines_under_it() {
    let start = Instant::now();
    let mut view = one_job(start, 20);
    let tall = Rect::new(0, 0, 40, 8);
    let pinned = pane(&mut view, tall, true, start);
    assert_eq!(
        rows_of(&pinned, tall),
        [
            "job job-a",
            "state: running · elapsed 0s",
            "command",
            "  ls",
            "log tail",
            "  log-17",
            "  log-18",
            "  log-19",
        ]
    );
    let mut view = one_job(start, 20);
    let low = Rect::new(0, 0, 40, 7);
    let whole = pane(&mut view, low, true, start);
    assert_eq!(
        rows_of(&whole, low),
        [
            "job job-a",
            "state: running · elapsed 0s",
            "command",
            "  ls",
            "log tail",
            "  log-00",
            "↓ more · pgdn",
        ]
    );
}

#[test]
fn a_run_scrolls_whole_its_heading_with_it() {
    let start = Instant::now();
    let mut view = view(start);
    view.detail.show(
        "run-a",
        State::Running,
        Files {
            task: Some((0..30).map(|i| format!("task-{i:02}")).collect::<Vec<_>>().join("\n")),
            ..Files::default()
        },
    );
    view.rows.push(Row {
        id: "run-a".to_owned(),
        kind: Kind::Run,
        ..view_row(start)
    });
    let rect = Rect::new(0, 0, 40, 12);
    assert_eq!(pane(&mut view, rect, true, start)[0], "run run-a");
    assert!(view.scroll_detail(5));
    let scrolled = pane(&mut view, rect, true, start);
    assert!(
        !scrolled.iter().any(|line| line.starts_with("run run-a")),
        "{scrolled:?}"
    );
}

fn view_row(start: Instant) -> Row {
    let mut view = view(start);
    view.job_started("x", "x", None, start);
    view.rows.remove(0)
}

#[test]
fn another_row_starts_at_its_own_top() {
    let start = Instant::now();
    let mut view = one_job(start, 20);
    view.detail_scroll.row = Some("job-other".to_owned());
    view.detail_scroll.top = 3;
    view.detail_scroll.follow = Some(true);
    let low = Rect::new(0, 0, 40, 7);
    assert_eq!(pane(&mut view, low, true, start)[0], "job job-a");
}

#[test]
fn leaving_the_end_of_the_log_stops_the_follow_and_coming_back_resumes_it() {
    let start = Instant::now();
    let mut view = one_job(start, 20);
    let rect = Rect::new(0, 0, 40, 8);
    let last = |view: &mut JobsView| pane(view, rect, true, start)[7].clone();
    assert_eq!(last(&mut view), "  log-19");
    assert!(view.scroll_detail(-4));
    assert_eq!(last(&mut view), "↓ more · pgdn");
    // New output while the operator reads above: the view stays.
    view.detail.show("job-a", State::Running, log(25));
    let held = pane(&mut view, rect, true, start);
    assert_eq!(held[5], "  log-13", "{held:?}");
    // Part of the way down is still not following.
    assert!(view.scroll_detail(2));
    assert_eq!(last(&mut view), "↓ more · pgdn");
    view.detail.show("job-a", State::Running, log(30));
    assert_eq!(pane(&mut view, rect, true, start)[5], "  log-15");
    // All the way down follows again.
    assert!(view.scroll_detail(100));
    assert_eq!(last(&mut view), "  log-29");
    view.detail.show("job-a", State::Running, log(33));
    assert_eq!(last(&mut view), "  log-32");
}

#[test]
fn a_page_is_the_lines_under_the_pinned_ones_less_one() {
    let start = Instant::now();
    let mut view = one_job(start, 20);
    let rect = Rect::new(0, 0, 40, 10);
    pane(&mut view, rect, true, start);
    assert_eq!(view.detail_scroll.page, 4, "5 lines of log, one kept in view");
    let press = |view: &mut JobsView, code| view.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    assert!(press(&mut view, KeyCode::PageUp));
    assert_eq!(pane(&mut view, rect, true, start)[5], "  log-11");
    assert!(press(&mut view, KeyCode::PageDown));
    assert_eq!(pane(&mut view, rect, true, start)[5], "  log-15");
}

#[test]
fn the_wheel_scrolls_the_detail_under_the_pointer_and_the_list_elsewhere() {
    let start = Instant::now();
    let mut view = view(start);
    view.job_started("job-b", "sleep 1", None, start);
    view.job_started("job-a", "ls", None, start + Duration::from_secs(1));
    view.detail.show("job-a", State::Running, log(40));
    let area = Rect::new(0, 0, 40, 40);
    let mut buf = Buffer::empty(area);
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        now: start,
        low_motion: true,
        icons: IconMode::Unicode,
    };
    view.render(area, &mut buf, &cx);
    let (_, rows) = shell::split(area, view.split_pct);
    let layout = view.rows_layout(rows);
    let detail = layout.detail.expect("room for the detail");
    let legend = layout.legend.expect("a legend");
    let end = view.detail_scroll.top;
    assert!(end > 6, "the log is longer than the pane");
    let mouse = |view: &mut JobsView, kind, row| {
        view.on_mouse(
            MouseEvent {
                kind,
                column: 1,
                row,
                modifiers: KeyModifiers::NONE,
            },
            area,
            Wheel {
                rows: 3,
                ..Wheel::default()
            },
        )
    };
    for row in [detail.y, detail.y + 2, detail.bottom() - 1] {
        let before = view.detail_scroll.top;
        assert!(mouse(&mut view, MouseEventKind::ScrollUp, row));
        assert_eq!(view.detail_scroll.top, before - 3, "row {row}");
        assert!(!view.wheeled, "the list did not move");
        assert!(mouse(&mut view, MouseEventKind::ScrollDown, row));
        assert_eq!(view.detail_scroll.top, before, "row {row}");
    }
    for row in [layout.list.y, legend.y] {
        view.wheeled = false;
        assert!(mouse(&mut view, MouseEventKind::ScrollUp, row));
        assert_eq!(view.detail_scroll.top, end, "row {row} is not the detail");
        assert!(view.wheeled, "row {row} scrolls the list");
    }
    // A click in the detail keeps the selection.
    view.selected = Some("job-a".to_owned());
    assert!(mouse(&mut view, MouseEventKind::Down(MouseButton::Left), detail.y + 3));
    assert_eq!(view.selected.as_deref(), Some("job-a"));
}

#[test]
fn chords_are_not_row_keys_and_x_and_r_still_are() {
    let start = Instant::now();
    let mut view = view(start);
    view.job_started("job-a", "ls", Some(PathBuf::from("/tmp/a.log")), start);
    view.job_started("job-b", "ls", Some(PathBuf::from("/tmp/b.log")), start);
    view.rows.push(Row {
        id: "run-a".to_owned(),
        kind: Kind::Run,
        output: Some(PathBuf::from("/tmp/run.md")),
        started_ms: 0,
        ..view_row(start)
    });
    // The first row, a middle one and a run: every key has a row it would act on.
    for id in ["job-a", "job-b", "run-a"] {
        for held in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            for c in ['k', 'j', 'o', 'c', 'x', 's', 'r', 'f', 't', '/'] {
                view.selected = Some(id.to_owned());
                let used = view.on_key(KeyEvent::new(KeyCode::Char(c), held));
                assert!(!used, "{id} {held:?} {c}");
                assert_eq!(view.selected.as_deref(), Some(id), "{held:?} {c}");
                assert_eq!(view.take_request(), None, "{id} {held:?} {c}");
            }
        }
    }
    assert!(!view.filtering && !view.show_finished && view.sort == Sort::Start);
    assert!(
        !view.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        "no filter to clear"
    );
    view.selected = Some("job-a".to_owned());
    assert!(view.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)));
    assert!(matches!(view.take_request(), Some(ViewRequest::StopJob { .. })));
    view.selected = Some("run-a".to_owned());
    assert!(view.on_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)));
    assert!(matches!(view.take_request(), Some(ViewRequest::ReplyRun { .. })));
}

#[test]
fn new_usage_readings_redraw_the_tab_before_its_second_is_up() {
    let start = Instant::now();
    let mut view = view(start);
    view.job_started("job-a", "ls", None, start);
    // The selected row is finished and read, so the detail has nothing new either.
    view.job_started("job-done", "ls", None, start);
    view.job_finished("job-done", false, false, Some(0), start);
    view.show_finished = true;
    view.selected = Some("job-done".to_owned());
    view.detail.show("job-done", State::Done, Files::default());
    view.detail.settle("job-done");
    assert!(!view.tick(start, true), "nothing new");
    view.usage.deliver(Vec::new());
    assert!(view.tick(start, true), "the readings are drawn at once");
}

#[test]
fn a_finished_row_takes_no_stop_and_no_message() {
    let start = Instant::now();
    let mut view = view(start);
    view.job_started("job-a", "ls", None, start);
    view.job_finished("job-a", false, false, Some(0), start);
    view.rows.push(Row {
        id: "run-a".to_owned(),
        kind: Kind::Run,
        state: State::Done,
        ..view_row(start)
    });
    view.show_finished = true;
    for id in ["job-a", "run-a"] {
        view.selected = Some(id.to_owned());
        for c in ['c', 'x', 's', 'r'] {
            assert!(
                !view.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)),
                "{id} {c}"
            );
        }
    }
    assert_eq!(view.take_request(), None);
}

#[test]
fn enter_with_no_row_does_nothing_and_down_stops_at_the_last_row() {
    let start = Instant::now();
    let mut empty = view(start);
    assert!(!empty.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
    assert!(!empty.detail_full);
    let mut view = view(start);
    view.job_started("job-old", "ls", None, start);
    view.job_started("job-new", "ls", None, start + Duration::from_secs(1));
    for _ in 0..3 {
        view.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    assert_eq!(view.selected.as_deref(), Some("job-old"));
}

#[test]
fn a_command_of_60_thousand_bytes_is_kept_whole() {
    let start = Instant::now();
    let mut view = view(start);
    let command = "y".repeat(60_000);
    view.tool_started("call", "bash", &serde_json::json!({ "command": command }));
    view.job_started_from_call("job", "call", "receipt", None, start);
    assert_eq!(view.rows[0].command, command);
}

#[test]
fn the_view_wakes_for_the_elapsed_time_only_while_a_row_runs() {
    let start = Instant::now();
    let mut empty = view(start);
    assert_eq!(empty.next_deadline(start, true), None);
    assert!(!empty.tick(start + Duration::from_secs(2), true));
    let mut view = view(start);
    view.job_started("job-done", "ls", None, start);
    view.job_finished("job-done", false, false, Some(0), start);
    view.show_finished = true;
    view.selected = Some("job-done".to_owned());
    // The finished row has been read: nothing is left to wake for.
    view.detail.show("job-done", State::Done, Files::default());
    view.detail.settle("job-done");
    assert_eq!(view.next_deadline(start, true), None, "no row runs");
    view.job_started("job-live", "sleep 9", None, start);
    view.selected = Some("job-done".to_owned());
    assert_eq!(view.next_deadline(start, true), Some(start + REFRESH));
    assert_eq!(view.next_deadline(start, false), None, "hidden");
    // Once its second has passed the elapsed time is drawn again, with no news from any read.
    assert!(view.tick(start + Duration::from_secs(2), true));
}
