//! Tests of [`TodoView`] through [`SidePanel`]: widths, meta and badge, the empty state, scrolling.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_todo::{TodoItem, TodoState, TodoStatus};

use super::super::{MouseOutcome, SidePanel};
use super::*;
use crate::theme::Theme;

fn item(id: u64, text: &str, status: TodoStatus) -> TodoItem {
    TodoItem {
        id,
        text: text.to_owned(),
        status,
    }
}

/// One done item, one in progress, one pending.
fn fixture() -> TodoState {
    TodoState {
        items: vec![
            item(1, "write tests", TodoStatus::Done),
            item(2, "ship it", TodoStatus::InProgress),
            item(3, "docs", TodoStatus::Pending),
        ],
        next_id: 4,
    }
}

/// `n` pending items, `step 1` .. `step n`.
fn pending(n: u64) -> TodoState {
    TodoState {
        items: (1..=n)
            .map(|i| item(i, &format!("step {i}"), TodoStatus::Pending))
            .collect(),
        next_id: n + 1,
    }
}

/// A panel holding one [`TodoView`] with `state`.
fn panel(state: Option<TodoState>) -> SidePanel {
    let mut p = SidePanel::new(vec![Box::new(TodoView::default()) as Box<dyn SideView>], true);
    if let (Some(s), Some(v)) = (state, p.view_mut::<TodoView>()) {
        v.set_state(s);
    }
    p
}

/// Renders the panel over the whole `width` x `height` screen.
fn render(p: &mut SidePanel, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    p.render(area, &mut buf, &Theme::default(), Instant::now());
    buf
}

/// The text of row `y` past the divider's columns.
fn row(buf: &Buffer, y: u16) -> String {
    (crate::panel::side::DIVIDER_COLS..buf.area.width)
        .map(|x| buf[(x, y)].symbol())
        .collect()
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn wheel(kind: MouseEventKind) -> MouseEvent {
    MouseEvent {
        kind,
        column: 2,
        row: 2,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn renders_the_list_at_36_and_60_columns() {
    for width in [36, 60] {
        let mut p = panel(Some(fixture()));
        let buf = render(&mut p, width, 10);
        assert!(row(&buf, 0).contains("Todo"), "header at {width} columns");
        assert_eq!(row(&buf, 2).trim(), "Todo 1/3", "title at {width}");
        assert!(row(&buf, 3).contains("✓ write tests"), "done item at {width}");
        assert!(row(&buf, 4).contains("◐ ship it"), "open item at {width}");
        assert!(row(&buf, 5).contains("○ docs"), "pending item at {width}");
    }
}

#[test]
fn meta_counts_open_items_and_badge_is_the_count() {
    let view = TodoView {
        state: Some(fixture()),
        ..TodoView::default()
    };
    assert_eq!(view.meta(), "2 open");
    assert_eq!(view.badge(), Badge::Count(2));
    let mut p = panel(Some(fixture()));
    let buf = render(&mut p, 60, 10);
    assert!(row(&buf, 0).contains("2 open"), "meta in the header at 60 columns");
}

#[test]
fn all_done_says_0_open_and_has_no_badge() {
    let done = TodoState {
        items: vec![item(1, "a", TodoStatus::Done)],
        next_id: 2,
    };
    let view = TodoView {
        state: Some(done),
        ..TodoView::default()
    };
    assert_eq!(view.meta(), "0 open");
    assert_eq!(view.badge(), Badge::None);
}

#[test]
fn empty_state_has_no_meta_or_badge_and_says_no_items() {
    let view = TodoView::default();
    assert_eq!(view.meta(), "");
    assert_eq!(view.badge(), Badge::None);
    let mut p = panel(None);
    let buf = render(&mut p, 60, 10);
    assert!(
        row(&buf, 2).contains("no items · the agent adds them with its todo tool"),
        "body names what fills the list: {}",
        row(&buf, 2)
    );
    let mut p = panel(Some(TodoState::default()));
    let buf = render(&mut p, 36, 10);
    let line = row(&buf, 2);
    assert!(line.contains("no items · the agent add"), "an empty list too: {line}");
    assert!(line.trim_end().ends_with('…'), "cut with the column's ellipsis: {line}");
}

#[test]
fn up_and_down_scroll_the_list_and_stop_at_the_ends() {
    // 9 pending items: the title and every item (10 lines; the tab has no window and no "more" line) over a 3-row body.
    let mut p = panel(Some(pending(9)));
    p.set_focused(true);
    let buf = render(&mut p, 36, 8);
    assert!(row(&buf, 2).contains("Todo 0/9"), "the title first");

    assert!(p.handle_key(key(KeyCode::Down)));
    let buf = render(&mut p, 36, 8);
    assert!(row(&buf, 2).contains("○ step 1"), "one line down: the first item");

    assert!(p.handle_key(key(KeyCode::Up)));
    let buf = render(&mut p, 36, 8);
    assert!(row(&buf, 2).contains("Todo 0/9"), "one line up: the title");

    for _ in 0..20 {
        p.handle_key(key(KeyCode::Down));
    }
    let buf = render(&mut p, 36, 8);
    assert!(
        row(&buf, 4).contains("○ step 9"),
        "the last window ends with the last item: {:#?}",
        screen(&mut p, 36, 8)
    );
    assert!(
        !(2..5).any(|y| row(&buf, y).contains("more")),
        "no count line in the tab"
    );
    assert!(row(&buf, 5).contains("↑↓ scroll"), "the legend is the last body row");

    for _ in 0..20 {
        p.handle_key(key(KeyCode::Up));
    }
    let buf = render(&mut p, 36, 8);
    assert!(row(&buf, 2).contains("Todo 0/9"), "back at the top");
}

#[test]
fn other_keys_are_not_used() {
    let mut p = panel(Some(pending(3)));
    p.set_focused(true);
    assert!(!p.handle_key(key(KeyCode::Char('x'))));
}

#[test]
fn wheel_over_the_body_scrolls_one_line() {
    let mut p = panel(Some(pending(9)));
    let _ = render(&mut p, 36, 8);
    // The body starts at column 1 (the divider is column 0) and rows 2 and up (under the header and its rule).
    let out = p.handle_mouse(wheel(MouseEventKind::ScrollDown));
    assert_eq!(out, MouseOutcome::Consumed);
    let buf = render(&mut p, 36, 8);
    assert!(
        row(&buf, 2).contains("○ step 1"),
        "one line down: past the title, the first item"
    );
}

/// The whole screen as text, one line per row (the divider is column 0).
fn screen(p: &mut SidePanel, width: u16, height: u16) -> String {
    let buf = render(p, width, height);
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn snapshot_todo_at_36_columns() {
    let mut p = panel(Some(fixture()));
    insta::assert_snapshot!("todo_36", screen(&mut p, 36, 8));
}

#[test]
fn snapshot_todo_at_60_columns() {
    let mut p = panel(Some(fixture()));
    insta::assert_snapshot!("todo_60", screen(&mut p, 60, 8));
}

#[test]
fn snapshot_empty_todo_at_60_columns() {
    let mut p = panel(None);
    insta::assert_snapshot!("todo_empty_60", screen(&mut p, 60, 5));
}

/// A view an extension writes: only the required methods.
struct Ext;

impl SideView for Ext {
    fn id(&self) -> &'static str {
        "ext"
    }
    fn title(&self) -> &'static str {
        "Ext"
    }
    fn icon(&self) -> ViewIcon {
        ViewIcon::Tests
    }
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCtx<'_>) {
        buf.set_stringn(
            area.x,
            area.y,
            "from ext",
            usize::from(area.width),
            ratatui::style::Style::default(),
        );
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[test]
fn an_extension_view_registers_after_the_todo_tab_and_takes_the_next_number() {
    let mut p = SidePanel::new(vec![Box::new(TodoView::default()) as Box<dyn SideView>], true);
    assert_eq!(p.register(Box::new(Ext)), Some(1), "appended after the built-in");
    assert_eq!(p.register(Box::new(Ext)), None, "the same id again is refused");
    assert!(p.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::ALT)));
    assert_eq!(p.current_id(), Some("ext"), "alt+2 selects the extension view");
    let buf = render(&mut p, 60, 6);
    assert!(row(&buf, 2).contains("from ext"), "its body is drawn");
    assert!(p.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::ALT)));
    assert_eq!(p.current_id(), Some("todo"), "alt+1 is still the Todo tab");
    assert!(p.view::<TodoView>().is_some(), "the built-in is still there");
}

/// How many times the list's rows were built.
fn builds(p: &SidePanel) -> usize {
    p.view::<TodoView>().map_or(0, |v| v.builds)
}

#[test]
fn the_rows_are_built_once_per_width_until_the_state_changes() {
    let mut p = panel(Some(pending(30)));
    let theme = Theme::default();
    let frame = |p: &mut SidePanel, width: u16| {
        let mut buf = Buffer::empty(Rect::new(0, 0, width, 10));
        p.render(Rect::new(0, 0, width, 10), &mut buf, &theme, Instant::now());
    };
    frame(&mut p, 30);
    assert_eq!(builds(&p), 1, "the first frame builds the rows");
    frame(&mut p, 30);
    assert_eq!(builds(&p), 1, "a frame at the same width reuses them");
    frame(&mut p, 31);
    assert_eq!(builds(&p), 2, "a new width builds them again");
    p.view_mut::<TodoView>().expect("the view").set_state(pending(5));
    frame(&mut p, 31);
    assert_eq!(builds(&p), 3, "a new state builds them again");
    frame(&mut p, 31);
    assert_eq!(builds(&p), 3, "and the frame after it reuses them");
}
