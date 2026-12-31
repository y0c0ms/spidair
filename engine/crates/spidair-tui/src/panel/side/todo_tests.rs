//! Tests of [`TodoView`] through [`SidePanel`]: widths, meta and badge, the empty state, scrolling.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_session::{InboxItem, Question};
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

/// An open question with `options`, its default and no answer.
fn question(id: &str, options: &[&str], default: Option<&str>) -> InboxItem {
    InboxItem::Question(Question {
        id: id.into(),
        text: format!("question {id}?"),
        run: None,
        options: options.iter().map(|o| (*o).to_owned()).collect(),
        default: default.map(str::to_owned),
        recommended: None,
        answer: None,
        by_default: false,
        asked_at: 1,
        answered_at: None,
        done: false,
        also_asked: false,
        handle: None,
        notice: false,
        closed: None,
    })
}

/// A question the snapshot still has but the Todo tab must not show: answered or dismissed.
fn closed(id: &str, done: bool, answer: Option<&str>) -> InboxItem {
    let InboxItem::Question(mut q) = question(id, &[], None) else {
        unreachable!("question builds a question")
    };
    q.done = done;
    q.answer = answer.map(str::to_owned);
    InboxItem::Question(q)
}

#[test]
fn renders_the_list_at_36_and_60_columns() {
    for width in [36, 60] {
        let mut p = panel(Some(fixture()));
        let buf = render(&mut p, width, 10);
        assert!(row(&buf, 0).contains("Todo"), "header at {width} columns");
        assert_eq!(row(&buf, 2).trim(), "Todo 1/3", "title at {width}");
        assert!(row(&buf, 3).contains("+ write tests"), "done item at {width}");
        assert!(row(&buf, 4).contains("» ship it"), "open item at {width}");
        assert!(row(&buf, 5).contains("· docs"), "pending item at {width}");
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
        row(&buf, 2).contains("no items") && row(&buf, 3).contains("the agent keeps its task list here"),
        "body names what fills the list: {}",
        row(&buf, 3)
    );
    let mut p = panel(Some(TodoState::default()));
    let buf = render(&mut p, 36, 10);
    let rows: Vec<String> = (0..10).map(|y| row(&buf, y)).collect();
    assert!(rows[2].contains("no items"), "an empty list too: {rows:#?}");
    assert!(
        rows.iter().any(|row| row.trim_end().ends_with("steps")),
        "the whole sentence, wrapped: {rows:#?}"
    );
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
    assert!(row(&buf, 2).contains("· step 1"), "one line down: the first item");

    assert!(p.handle_key(key(KeyCode::Up)));
    let buf = render(&mut p, 36, 8);
    assert!(row(&buf, 2).contains("Todo 0/9"), "one line up: the title");

    for _ in 0..20 {
        p.handle_key(key(KeyCode::Down));
    }
    let buf = render(&mut p, 36, 8);
    assert!(
        row(&buf, 4).contains("· step 9"),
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
        row(&buf, 2).contains("· step 1"),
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

#[test]
fn an_open_question_is_at_the_top_above_the_todo_items() {
    let mut p = panel(Some(fixture()));
    p.view_mut::<TodoView>()
        .expect("the view")
        .set_questions(&[question("q1", &["yes", "skip"], Some("skip"))]);
    let buf = render(&mut p, 60, 14);
    let line_of = |needle: &str| (0..14).find(|&y| row(&buf, y).contains(needle));
    let need = line_of("Needs you").expect("the Needs you heading");
    let question_line = line_of("question q1?").expect("the question's text");
    let list = line_of("Todo 1/3").expect("the todo list's title");
    assert!(need < question_line, "the heading comes before the question");
    assert!(question_line < list, "the question is above the todo items");
    assert!(row(&buf, question_line + 1).contains("○ yes"), "its first option");
    assert!(
        row(&buf, question_line + 2).contains("● skip (default)"),
        "the default is picked"
    );
}

#[test]
fn an_answer_by_option_sends_the_request_the_board_sent() {
    let mut view = TodoView::default();
    view.set_questions(&[question("q1", &["yes", "skip"], Some("skip"))]);
    assert!(view.on_key(key(KeyCode::Enter)), "enter sends the picked option");
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::AnswerQuestion {
            id: "q1".into(),
            answer: "skip".into()
        }),
        "the default is picked first"
    );
    assert!(view.on_key(key(KeyCode::Left)));
    assert!(view.on_key(key(KeyCode::Enter)));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::AnswerQuestion {
            id: "q1".into(),
            answer: "yes".into()
        })
    );
    assert_eq!(view.take_request(), None, "taken once");
}

#[test]
fn an_answer_typed_is_sent_and_esc_drops_it() {
    let mut view = TodoView::default();
    view.set_questions(&[question("q2", &[], None)]);
    assert!(view.on_key(key(KeyCode::Char('e'))));
    assert!(view.takes_text() && view.takes_esc(), "a typed answer takes the keys");
    for c in "north".chars() {
        view.on_key(key(KeyCode::Char(c)));
    }
    view.on_key(key(KeyCode::Enter));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::AnswerQuestion {
            id: "q2".into(),
            answer: "north".into()
        })
    );
    assert!(!view.takes_text(), "sent: the keys are the list's again");
    view.on_key(key(KeyCode::Char('e')));
    view.on_key(key(KeyCode::Char('x')));
    view.on_key(key(KeyCode::Esc));
    assert_eq!(view.take_request(), None, "esc sends nothing");
    assert!(!view.takes_text());
}

#[test]
fn d_dismisses_the_first_question_and_the_next_one_takes_the_keys_after_the_snapshot() {
    let mut view = TodoView::default();
    // Asked at the same time: the one written later is the newer one, and first.
    view.set_questions(&[question("q3", &["a"], None), question("q4", &["b"], None)]);
    view.on_key(key(KeyCode::Char('d')));
    assert_eq!(view.take_request(), Some(ViewRequest::DoneInbox { id: "q4".into() }));
    view.set_questions(&[question("q3", &["a"], None)]);
    view.on_key(key(KeyCode::Enter));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::AnswerQuestion {
            id: "q3".into(),
            answer: "a".into()
        })
    );
}

#[test]
fn answered_and_dismissed_questions_are_not_shown() {
    let mut view = TodoView::default();
    view.set_questions(&[
        closed("answered", false, Some("yes")),
        closed("dismissed", true, None),
        question("open", &[], None),
    ]);
    assert_eq!(view.meta(), "1 need you");
    assert_eq!(view.badge(), Badge::Count(1));
    let ids: Vec<&str> = view.questions.items().iter().map(|q| q.id.as_str()).collect();
    assert_eq!(ids, ["open"]);
}

#[test]
fn the_badge_and_the_meta_count_the_open_questions_with_the_todo_items() {
    let mut view = TodoView {
        state: Some(fixture()),
        ..TodoView::default()
    };
    view.set_questions(&[question("q", &["y"], None)]);
    assert_eq!(view.meta(), "1 need you · 2 open");
    assert_eq!(view.badge(), Badge::Count(3));
    let mut questions_only = TodoView::default();
    questions_only.set_questions(&[question("q", &["y"], None)]);
    assert_eq!(questions_only.meta(), "1 need you");
    assert_eq!(questions_only.badge(), Badge::Count(1));
}

#[test]
fn the_legend_names_the_question_keys_while_a_question_is_open() {
    let mut p = panel(Some(fixture()));
    p.view_mut::<TodoView>()
        .expect("the view")
        .set_questions(&[question("q", &["y"], None)]);
    let buf = render(&mut p, 60, 14);
    assert!(
        (0..14).any(|y| row(&buf, y).contains("enter send · ←→ pick")),
        "the question's keys"
    );
    let mut p = panel(Some(fixture()));
    let buf = render(&mut p, 60, 14);
    assert!(
        (0..14).any(|y| row(&buf, y).contains("↑↓ scroll")),
        "the list's key without questions"
    );
    assert!(
        !(0..14).any(|y| row(&buf, y).contains("enter send")),
        "and not the question's"
    );
}

#[test]
fn an_empty_needs_you_draws_nothing_and_the_list_is_as_before() {
    let mut p = panel(Some(fixture()));
    let before = screen(&mut p, 36, 8);
    p.view_mut::<TodoView>().expect("the view").set_questions(&[]);
    assert_eq!(screen(&mut p, 36, 8), before, "no question, the same screen");
    assert!(!before.contains("Needs you"));
    let mut empty = panel(None);
    empty.view_mut::<TodoView>().expect("the view").set_questions(&[]);
    let line = row(&render(&mut empty, 60, 10), 2);
    assert!(line.contains("no items"), "the empty line: {line}");
}

#[test]
fn snapshot_todo_with_a_question_at_60_columns() {
    let mut p = panel(Some(fixture()));
    let view = p.view_mut::<TodoView>().expect("the view");
    // Three hours after it was asked: the head says so.
    view.set_clock(3 * 60 * 60 * 1000 + 1);
    view.set_questions(&[question("q1", &["yes", "skip"], Some("skip"))]);
    insta::assert_snapshot!("todo_question_60", screen(&mut p, 60, 14));
}

/// The mark moved in the state and not on the screen, so Enter sent an answer the operator did not see.
#[test]
fn an_answer_key_redraws_the_answer() {
    let mut p = panel(Some(fixture()));
    p.set_focused(true);
    p.view_mut::<TodoView>()
        .unwrap()
        .set_questions(&[question("q", &["yes", "skip"], Some("skip"))]);
    let text = |p: &mut SidePanel| {
        let shown = render(p, 50, 20);
        (0..20).map(|y| row(&shown, y)).collect::<Vec<_>>().join("\n")
    };
    let before = text(&mut p);
    assert!(p.view_mut::<TodoView>().unwrap().on_key(key(KeyCode::Left)));
    let picked = text(&mut p);
    assert_ne!(before, picked, "the mark moved");
    let view = p.view_mut::<TodoView>().unwrap();
    for k in [
        KeyCode::Char('e'),
        KeyCode::Char('m'),
        KeyCode::Char('y'),
        KeyCode::Char('w'),
    ] {
        assert!(view.on_key(key(k)));
    }
    let typed = text(&mut p);
    assert!(typed.contains("myw"), "the typed answer is shown:\n{typed}");
}

/// A question above forty items, in a panel that shows ten rows, scrolled `down` rows.
fn scrolled_away(down: usize) -> SidePanel {
    let mut p = panel(Some(pending(40)));
    p.view_mut::<TodoView>()
        .unwrap()
        .set_questions(&[question("q", &["yes", "skip"], Some("skip"))]);
    render(&mut p, 36, 10);
    for _ in 0..down {
        p.view_mut::<TodoView>().unwrap().on_key(key(KeyCode::Down));
        render(&mut p, 36, 10);
    }
    p
}

#[test]
fn a_key_for_a_question_out_of_sight_shows_it_and_answers_nothing() {
    for code in [KeyCode::Enter, KeyCode::Char('d'), KeyCode::Char('e'), KeyCode::Right] {
        let mut p = scrolled_away(20);
        assert!(!screen(&mut p, 36, 10).contains("Needs you"));
        let view = p.view_mut::<TodoView>().unwrap();
        assert!(view.on_key(key(code)), "{code:?} is used");
        assert!(
            view.take_request().is_none() && !view.takes_text(),
            "{code:?} did nothing unseen"
        );
        let shown = screen(&mut p, 36, 10);
        assert!(shown.contains("Needs you") && shown.contains("skip"), "{shown}");
        // Now that it is on the screen, the key is the question's.
        let view = p.view_mut::<TodoView>().unwrap();
        view.on_key(key(KeyCode::Enter));
        assert!(view.take_request().is_some());
    }
}

#[test]
fn a_question_is_answered_as_long_as_one_of_its_rows_shows() {
    // The head, who asked, the question and its two options are the rows 0 to 4; row 5 is the blank after them.
    let mut p = scrolled_away(4);
    assert!(screen(&mut p, 36, 10).contains("skip"));
    let view = p.view_mut::<TodoView>().unwrap();
    view.on_key(key(KeyCode::Enter));
    assert!(view.take_request().is_some(), "its last option is on the screen");
    let mut p = scrolled_away(5);
    let view = p.view_mut::<TodoView>().unwrap();
    view.on_key(key(KeyCode::Enter));
    assert!(view.take_request().is_none());
}

#[test]
fn text_for_an_answer_that_was_scrolled_away_goes_on_into_it() {
    let mut p = scrolled_away(0);
    let view = p.view_mut::<TodoView>().unwrap();
    view.on_key(key(KeyCode::Char('e')));
    view.on_key(key(KeyCode::Char('n')));
    render(&mut p, 36, 10);
    for _ in 0..20 {
        p.view_mut::<TodoView>().unwrap().on_mouse(
            wheel(MouseEventKind::ScrollDown),
            Rect::new(0, 0, 36, 10),
            Wheel::default(),
        );
        render(&mut p, 36, 10);
    }
    assert!(!screen(&mut p, 36, 10).contains("Needs you"));
    p.view_mut::<TodoView>().unwrap().on_key(key(KeyCode::Char('o')));
    assert!(
        screen(&mut p, 36, 10).contains("no"),
        "both letters are in the answer, on the screen"
    );
    // Scrolled away again, Enter shows the answer before it sends it.
    for _ in 0..20 {
        p.view_mut::<TodoView>().unwrap().on_mouse(
            wheel(MouseEventKind::ScrollDown),
            Rect::new(0, 0, 36, 10),
            Wheel::default(),
        );
        render(&mut p, 36, 10);
    }
    let view = p.view_mut::<TodoView>().unwrap();
    view.on_key(key(KeyCode::Enter));
    assert!(view.take_request().is_none());
    view.on_key(key(KeyCode::Enter));
    assert!(view.take_request().is_some());
}

#[test]
fn keys_that_are_not_the_questions_scroll_the_list_as_before() {
    let mut p = scrolled_away(20);
    let before = p.view_mut::<TodoView>().unwrap().offset;
    let view = p.view_mut::<TodoView>().unwrap();
    assert!(!view.on_key(key(KeyCode::Char('x'))));
    assert!(view.on_key(key(KeyCode::Up)));
    assert_eq!(view.offset, before - 1);
    let mut free = panel(Some(pending(40)));
    free.view_mut::<TodoView>()
        .unwrap()
        .set_questions(&[question("free", &[], None)]);
    render(&mut free, 36, 10);
    let view = free.view_mut::<TodoView>().unwrap();
    view.offset = 20;
    assert!(
        !view.on_key(key(KeyCode::Left)),
        "a question without options has nothing to pick"
    );
    assert_eq!(view.offset, 20);
}

#[test]
fn a_paste_goes_into_the_answer_being_typed() {
    let mut view = TodoView::default();
    view.set_questions(&[question("q2", &[], None)]);
    assert!(!view.on_paste("north"), "no answer is being typed");
    view.on_key(key(KeyCode::Char('e')));
    assert!(view.on_paste("north\r\nby\twest\r"));
    view.on_key(key(KeyCode::Enter));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::AnswerQuestion {
            id: "q2".into(),
            answer: "north by west".into()
        })
    );
}

#[test]
fn a_tab_with_a_question_and_no_items_does_not_say_it_is_empty() {
    let mut p = panel(None);
    p.view_mut::<TodoView>()
        .expect("the view")
        .set_questions(&[question("q1", &["yes"], None)]);
    let buf = render(&mut p, 60, 20);
    let text: String = (0..20).map(|y| row(&buf, y)).collect();
    assert!(!text.contains("no items"), "{text}");
}
