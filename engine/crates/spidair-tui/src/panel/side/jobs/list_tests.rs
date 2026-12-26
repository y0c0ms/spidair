//! Tests of the Jobs tab's rows under the shell: the wheel, clicks under the rows, the row keys while the shell is the
//! selection, and the elapsed times after a suspend.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::*;
use crate::panel::side::{SidePanel, SideView};

const UNIX: u64 = 10_000_000;
/// A body with no room for the shell pane: two rows and the legend.
const ROWS_ONLY: Rect = Rect::new(0, 0, 60, 7);

/// `count` running jobs, `job-00` the newest, so the list shows them in that order.
fn view_with_jobs(count: u64, start: Instant) -> JobsView {
    let mut view = JobsView::new();
    view.set_clock(start, UNIX);
    view.shell = PanelTerminal::new("sh".to_owned(), PathBuf::from("/work"));
    for n in (0..count).rev() {
        let at = start + Duration::from_secs(count - n);
        view.job_started(&format!("job-{n:02}"), "sleep 300", None, at);
    }
    view
}

fn draw(view: &mut JobsView, area: Rect, now: Instant) -> Vec<String> {
    let mut buf = Buffer::empty(area);
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        now,
        low_motion: true,
        icons: IconMode::Unicode,
    };
    view.render(area, &mut buf, &cx);
    (area.y..area.bottom())
        .map(|y| (area.x..area.right()).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

fn mouse(kind: MouseEventKind, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column: 3,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn press(view: &mut JobsView, code: KeyCode) -> bool {
    view.on_key(KeyEvent::new(code, KeyModifiers::NONE))
}

#[test]
fn the_wheel_scrolls_the_rows_past_the_selection_until_a_key() {
    let start = Instant::now();
    let mut view = view_with_jobs(10, start);
    draw(&mut view, ROWS_ONLY, start);
    let wheel = Wheel { lines: 1, rows: 1 };
    assert!(view.on_mouse(mouse(MouseEventKind::ScrollDown, 1), ROWS_ONLY, wheel));
    let lines = draw(&mut view, ROWS_ONLY, start);
    assert!(lines[0].contains("job-01"), "the second row is on top: {lines:?}");
    assert!(view.on_mouse(mouse(MouseEventKind::ScrollDown, 1), ROWS_ONLY, wheel));
    assert!(draw(&mut view, ROWS_ONLY, start)[0].contains("job-02"));
    assert!(view.on_mouse(mouse(MouseEventKind::ScrollUp, 1), ROWS_ONLY, wheel));
    assert!(draw(&mut view, ROWS_ONLY, start)[0].contains("job-01"));
    // Scrolled far down, then the list shrinks: the offset stays inside it.
    for _ in 0..20 {
        view.on_mouse(mouse(MouseEventKind::ScrollDown, 1), ROWS_ONLY, wheel);
    }
    for n in 2..10 {
        view.job_finished(&format!("job-{n:02}"), false, false, None, start);
    }
    assert!(draw(&mut view, ROWS_ONLY, start)[0].contains("job-00"));
    // A key moves the selection, and the list follows it again.
    for n in 10..16 {
        view.job_started(&format!("job-{n:02}"), "sleep 300", None, start);
    }
    view.on_mouse(mouse(MouseEventKind::ScrollDown, 1), ROWS_ONLY, wheel);
    view.on_mouse(mouse(MouseEventKind::ScrollDown, 1), ROWS_ONLY, wheel);
    assert!(press(&mut view, KeyCode::Down));
    let lines = draw(&mut view, ROWS_ONLY, start).join("\n");
    let selected = view.selected.clone().expect("a selected row");
    assert!(lines.contains(&selected), "{selected} is in view:\n{lines}");
}

#[test]
fn a_click_on_the_legend_or_under_the_rows_selects_nothing() {
    let start = Instant::now();
    let mut view = view_with_jobs(6, start);
    // 13 lines: four rows of three and the legend.
    let area = Rect::new(0, 0, 60, 7);
    draw(&mut view, area, start);
    let click = |row| mouse(MouseEventKind::Down(MouseButton::Left), row);
    assert!(!view.on_mouse(click(6), area, Wheel::default()), "the legend");
    assert_eq!(view.selected, None);
    assert!(view.on_mouse(click(3), area, Wheel::default()), "the second row");
    assert_eq!(view.selected.as_deref(), Some("job-01"));
}

#[test]
fn while_the_shell_is_the_selection_no_row_is_marked_or_acted_on() {
    let start = Instant::now();
    let area = Rect::new(0, 0, 60, 20);
    let view = view_with_jobs(2, start);
    let mut side = SidePanel::new(vec![Box::new(view) as Box<dyn SideView>], false);
    side.set_focused(true);
    let draw = |side: &mut SidePanel| {
        let mut buf = Buffer::empty(area);
        side.render(area, &mut buf, &Theme::default(), start);
        (0..20)
            .flat_map(|y| (0..60).map(move |x| (x, y)))
            .map(|at| buf[at].symbol())
            .collect::<String>()
    };
    let bar = icons::glyphs(IconMode::Unicode).edge_bar;
    let marked = draw(&mut side).matches(bar).count();
    assert!(side.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)));
    assert_eq!(
        draw(&mut side).matches(bar).count(),
        marked - 1,
        "the row's bar is gone"
    );
    let view = side.view_mut::<JobsView>().expect("the jobs tab");
    for row_key in ['o', 'c', 's', 'x', 'r'] {
        assert!(!press(view, KeyCode::Char(row_key)), "{row_key}");
    }
    assert_eq!(view.take_request(), None);
    // Back on the rows, `x` asks to stop the first one.
    assert!(press(view, KeyCode::Down));
    assert!(press(view, KeyCode::Char('x')));
    assert!(matches!(view.take_request(), Some(ViewRequest::StopJob { .. })));
}

#[test]
fn elapsed_times_count_the_time_the_laptop_slept() {
    let start = Instant::now();
    let slept = Duration::from_hours(8);
    let mut view = view_with_jobs(1, start);
    // The system clock was last read eight hours ago, the instants say two seconds: a suspend.
    view.clock.catch_up(start, SystemTime::now() - slept);
    assert!(view.tick(start + Duration::from_secs(2), true));
    let elapsed = view.clock.unix_at(start + Duration::from_secs(2)) - UNIX;
    let want = slept.as_secs() * 1000;
    assert!(elapsed >= want && elapsed < want + 60_000, "{elapsed}");
}
