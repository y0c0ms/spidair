//! The questions of the Todo tab that nobody has to answer any more: the ones closed under `seen`, `D` for all of them,
//! newest first with who asked and when, and a count of only what waits. Through [`TodoView`] as the app drives it.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_session::{InboxItem, Question, RunRef};

use super::*;
use crate::theme::Theme;

/// The time the tests count the ages from, unix ms.
const NOW: u64 = 1_800_000_000_000;
const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// A waiting question of the session's agent asked `ago` ms before [`NOW`].
fn asked(id: &str, ago: u64) -> Question {
    Question {
        id: id.to_owned(),
        text: format!("question {id}?"),
        asked_at: NOW - ago,
        ..Question::default()
    }
}

fn of_run(mut q: Question, agent: &str) -> Question {
    q.run = Some(RunRef {
        id: format!("run-{}", q.id),
        agent: agent.to_owned(),
    });
    q
}

fn closed(mut q: Question, why: &str) -> Question {
    q.done = true;
    q.closed = Some(why.to_owned());
    q
}

fn items(questions: Vec<Question>) -> Vec<InboxItem> {
    questions.into_iter().map(InboxItem::Question).collect()
}

fn view(questions: Vec<Question>) -> TodoView {
    let mut view = TodoView::default();
    view.set_clock(NOW);
    view.set_questions(&items(questions));
    view
}

fn draw(view: &mut TodoView, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: IconMode::Unicode,
    };
    view.render(area, &mut buf, &cx);
    (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn press(view: &mut TodoView, code: KeyCode) -> bool {
    view.on_key(KeyEvent::new(code, KeyModifiers::NONE))
}

/// `D` as a terminal sends it, with shift.
fn shift_d(view: &mut TodoView) -> bool {
    view.on_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::SHIFT))
}

/// The row of `needle` on the screen `drawn`.
fn row_of(drawn: &str, needle: &str) -> usize {
    drawn
        .lines()
        .position(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} is on screen:\n{drawn}"))
}

#[test]
fn the_newest_is_first_and_each_says_who_asked_and_when() {
    let mut notice = asked("guard", 2 * HOUR);
    notice.notice = true;
    let mut t = view(vec![
        of_run(asked("old", 3 * DAY), "worker"),
        notice,
        asked("new", 10_000),
        of_run(asked("weeks", 15 * DAY), "scout"),
        asked("minutes", 5 * MINUTE),
    ]);
    let drawn = draw(&mut t, 40, 40);
    let order = [
        "agent · just now",
        "agent · 5m ago",
        "command guard · 2h ago",
        "worker · 3d ago",
        "scout · 2w ago",
    ];
    let rows: Vec<usize> = order.iter().map(|head| row_of(&drawn, head)).collect();
    assert!(rows.windows(2).all(|pair| pair[0] < pair[1]), "{rows:?}\n{drawn}");
    assert_eq!(
        row_of(&drawn, "question new?"),
        rows[0] + 1,
        "the head is over its question"
    );
}

#[test]
fn closed_questions_are_counted_under_seen_and_listed_with_why() {
    let mut t = view(vec![
        asked("open", MINUTE),
        closed(of_run(asked("dead", 3 * DAY), "worker"), "its run ended"),
        closed(asked("chat", HOUR), "answered in the chat"),
    ]);
    assert_eq!(SideView::meta(&t), "1 need you", "only what waits");
    assert_eq!(SideView::badge(&t), Badge::Count(1));
    let drawn = draw(&mut t, 40, 30);
    assert!(drawn.contains("▸ seen · 2 (s shows)"), "{drawn}");
    assert!(!drawn.contains("question dead?"), "{drawn}");

    assert!(press(&mut t, KeyCode::Char('s')));
    let drawn = draw(&mut t, 60, 30);
    assert!(drawn.contains("▾ seen · 2 (s hides)"), "{drawn}");
    // The newest first, each with why it closed, who asked and when.
    assert!(
        row_of(&drawn, "question chat?") < row_of(&drawn, "question dead?"),
        "{drawn}"
    );
    assert!(drawn.contains("answered in the chat · agent · 1h ago"), "{drawn}");
    assert!(drawn.contains("its run ended · worker · 3d ago"), "{drawn}");

    press(&mut t, KeyCode::Char('s'));
    assert!(!draw(&mut t, 40, 30).contains("question dead?"));
}

#[test]
fn a_click_on_the_seen_line_lists_them() {
    let mut t = view(vec![closed(asked("gone", DAY), "dismissed")]);
    let drawn = draw(&mut t, 40, 20);
    let row = u16::try_from(row_of(&drawn, "seen · 1")).expect("a row");
    let click = |row| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 3,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let wheel = Wheel { lines: 1, rows: 1 };
    assert!(!t.on_mouse(click(row + 1), Rect::default(), wheel), "only on the line");
    assert!(t.on_mouse(click(row), Rect::default(), wheel));
    assert!(draw(&mut t, 40, 20).contains("question gone?"));
    assert!(t.on_mouse(click(row), Rect::default(), wheel));
    assert!(!draw(&mut t, 40, 20).contains("question gone?"));
}

#[test]
fn listing_the_closed_ones_brings_them_into_a_short_pane() {
    let mut t = view(vec![closed(asked("gone", DAY), "dismissed")]);
    let drawn = draw(&mut t, 40, 5);
    assert!(!drawn.contains("question gone?"), "{drawn}");
    press(&mut t, KeyCode::Char('s'));
    let drawn = draw(&mut t, 40, 5);
    assert!(drawn.contains("question gone?"), "{drawn}");
    // Once: the operator scrolls from there.
    press(&mut t, KeyCode::Up);
    assert!(draw(&mut t, 40, 5).contains("several steps"));
}

#[test]
fn a_narrow_column_shortens_the_seen_line_and_keeps_the_keys_of_the_yes() {
    let mut t = view(vec![closed(asked("gone", DAY), "dismissed"), asked("a", MINUTE)]);
    let drawn = draw(&mut t, 18, 30);
    assert!(drawn.contains("▸ seen · 1 (s)"), "{drawn}");
    shift_d(&mut t);
    assert!(draw(&mut t, 18, 30).contains("y all · esc keep"));
}

#[test]
fn with_only_closed_ones_the_todo_list_keeps_its_place() {
    let mut t = view(vec![closed(asked("gone", DAY), "a day old")]);
    let drawn = draw(&mut t, 40, 20);
    assert!(drawn.contains("no items"), "the list still says it is empty:\n{drawn}");
    assert!(!drawn.contains("Needs you"), "{drawn}");
    assert_eq!(SideView::meta(&t), "");
    assert_eq!(SideView::badge(&t), Badge::None);
    assert!(!shift_d(&mut t), "nothing to dismiss");
    assert!(!press(&mut t, KeyCode::Enter));
}

#[test]
fn capital_d_asks_once_and_only_y_dismisses_all() {
    let mut t = view(vec![asked("a", MINUTE), asked("b", HOUR), asked("c", DAY)]);
    draw(&mut t, 40, 30);
    assert!(shift_d(&mut t));
    let drawn = draw(&mut t, 40, 30);
    assert!(
        row_of(&drawn, "Dismiss all 3?") < row_of(&drawn, "y yes · any other key keeps them"),
        "{drawn}"
    );
    assert!(drawn.contains("y all · esc keep"), "the legend:\n{drawn}");
    assert!(SideView::takes_esc(&t));
    assert!(press(&mut t, KeyCode::Esc));
    assert_eq!(t.take_request(), None, "esc keeps them");
    assert!(!draw(&mut t, 40, 30).contains("Dismiss all"));
    for kept in [KeyCode::Char('n'), KeyCode::Enter, KeyCode::Char('d'), KeyCode::Down] {
        shift_d(&mut t);
        assert!(press(&mut t, kept), "{kept:?} is used up");
        assert_eq!(t.take_request(), None, "{kept:?} answers and dismisses nothing");
        assert!(!SideView::takes_esc(&t));
    }
    shift_d(&mut t);
    press(&mut t, KeyCode::Char('y'));
    let ids = ["a", "b", "c"].map(str::to_owned).to_vec();
    assert_eq!(t.take_request(), Some(ViewRequest::DismissInbox { ids }));
}

#[test]
fn a_question_that_waits_for_its_yes_is_dropped_when_the_keys_leave() {
    let mut t = view(vec![asked("a", MINUTE)]);
    draw(&mut t, 40, 30);
    shift_d(&mut t);
    t.lost_focus();
    assert!(!draw(&mut t, 40, 30).contains("Dismiss all"));
    press(&mut t, KeyCode::Char('y'));
    assert_eq!(t.take_request(), None);
}

#[test]
fn a_newer_question_takes_the_first_place_but_not_a_key_on_its_way() {
    let mut first = asked("first", HOUR);
    first.options = vec!["yes".to_owned(), "no".to_owned()];
    let mut t = view(vec![first.clone()]);
    draw(&mut t, 40, 30);
    let mut newer = asked("newer", 0);
    newer.options = vec!["go".to_owned()];
    t.set_questions(&items(vec![first.clone(), newer]));
    let drawn = draw(&mut t, 40, 30);
    assert!(
        row_of(&drawn, "question newer?") < row_of(&drawn, "question first?"),
        "{drawn}"
    );
    // The enter and the d that were meant for the question that stood there do nothing.
    assert!(press(&mut t, KeyCode::Enter));
    assert!(press(&mut t, KeyCode::Char('d')));
    assert_eq!(t.take_request(), None);
    t.questions.rest();
    press(&mut t, KeyCode::Enter);
    assert_eq!(
        t.take_request(),
        Some(ViewRequest::AnswerQuestion {
            id: "newer".to_owned(),
            answer: "go".to_owned(),
        })
    );
    // The one answered leaves: the next has the keys at once.
    t.set_questions(&items(vec![first]));
    press(&mut t, KeyCode::Enter);
    assert!(matches!(t.take_request(), Some(ViewRequest::AnswerQuestion { id, .. }) if id == "first"));
}

#[test]
fn the_question_the_operator_is_on_keeps_the_first_place() {
    let mut first = asked("first", HOUR);
    first.options = vec!["yes".to_owned(), "no".to_owned()];
    for on_it in [KeyCode::Right, KeyCode::Char('e')] {
        let mut t = view(vec![first.clone()]);
        draw(&mut t, 40, 30);
        press(&mut t, on_it);
        t.set_questions(&items(vec![first.clone(), asked("newer", 0)]));
        let drawn = draw(&mut t, 40, 30);
        assert!(
            row_of(&drawn, "question first?") < row_of(&drawn, "question newer?"),
            "{drawn}"
        );
        if on_it == KeyCode::Right {
            press(&mut t, KeyCode::Enter);
        } else {
            press(&mut t, KeyCode::Char('x'));
            press(&mut t, KeyCode::Enter);
        }
        assert!(matches!(t.take_request(), Some(ViewRequest::AnswerQuestion { id, .. }) if id == "first"));
    }
}

#[test]
fn the_ages_move_with_the_minute_while_the_tab_is_shown() {
    let now = Instant::now();
    let mut t = view(vec![asked("a", 0)]);
    assert!(draw(&mut t, 40, 20).contains("just now"));
    assert!(!t.tick_shown(now, true), "the same minute");
    assert_eq!(t.deadline_shown(now, true), Some(now + Duration::from_secs(30)));
    assert_eq!(t.deadline_shown(now, false), None);
    t.clock = Some(NOW + 2 * MINUTE);
    assert!(!t.tick_shown(now, false), "hidden");
    assert!(t.tick_shown(now, true));
    assert!(draw(&mut t, 40, 20).contains("2m ago"));
    let mut none = view(Vec::new());
    draw(&mut none, 40, 20);
    none.clock = Some(NOW + DAY);
    assert!(!none.tick_shown(now, true), "nothing has an age");
    assert_eq!(none.deadline_shown(now, true), None);
}

/// The operator's session: 72 dead questions among hundreds, and the tab still says only what waits.
#[test]
fn hundreds_of_old_questions_count_for_nothing_and_are_built_once() {
    let mut all: Vec<Question> = (0..500u64)
        .map(|n| closed(of_run(asked(&format!("old{n}"), DAY + n), "worker"), "its run ended"))
        .collect();
    all.push(asked("waiting", MINUTE));
    let mut t = view(all);
    assert_eq!(SideView::meta(&t), "1 need you");
    assert_eq!(SideView::badge(&t), Badge::Count(1));
    let drawn = draw(&mut t, 30, 12);
    assert!(drawn.contains("question waiting?"), "{drawn}");
    press(&mut t, KeyCode::Char('s'));
    for _ in 0..3 {
        draw(&mut t, 30, 12);
    }
    assert_eq!(t.builds, 2, "one build before `s` and one after it");
}

#[test]
fn a_question_that_arrives_after_d_asked_is_not_dismissed() {
    let mut t = view(vec![asked("a", HOUR), asked("b", DAY)]);
    draw(&mut t, 40, 30);
    shift_d(&mut t);
    t.set_questions(&items(vec![asked("a", HOUR), asked("b", DAY), asked("newer", 0)]));
    let drawn = draw(&mut t, 40, 30);
    assert!(drawn.contains("Dismiss all 2?"), "the two it asked about:\n{drawn}");
    press(&mut t, KeyCode::Char('y'));
    assert_eq!(
        t.take_request(),
        Some(ViewRequest::DismissInbox {
            ids: vec!["a".to_owned(), "b".to_owned()]
        })
    );
}

#[test]
fn a_question_that_closes_while_it_is_answered_stands_until_sent_or_dropped() {
    for end in [KeyCode::Esc, KeyCode::Enter] {
        let mut t = view(vec![asked("mine", MINUTE), asked("other", HOUR)]);
        draw(&mut t, 40, 30);
        press(&mut t, KeyCode::Char('e'));
        press(&mut t, KeyCode::Char('o'));
        t.set_questions(&items(vec![
            closed(asked("mine", MINUTE), "its run ended"),
            asked("other", HOUR),
        ]));
        // The rest of the word goes into the answer, not to the next question: `d` would dismiss it.
        press(&mut t, KeyCode::Char('d'));
        assert_eq!(t.take_request(), None);
        let drawn = draw(&mut t, 40, 30);
        assert!(drawn.contains("answer: od_"), "{drawn}");
        press(&mut t, end);
        let sent = t.take_request();
        if end == KeyCode::Enter {
            assert!(matches!(sent, Some(ViewRequest::AnswerQuestion { id, .. }) if id == "mine"));
        } else {
            assert_eq!(sent, None);
            assert_eq!(SideView::meta(&t), "1 need you");
        }
    }
}

#[test]
fn a_key_on_its_way_does_not_reach_the_question_under_one_that_closed_by_itself() {
    let mut t = view(vec![asked("gone", MINUTE), asked("next", HOUR)]);
    draw(&mut t, 40, 30);
    t.set_questions(&items(vec![
        closed(asked("gone", MINUTE), "a day old"),
        asked("next", HOUR),
    ]));
    press(&mut t, KeyCode::Char('d'));
    press(&mut t, KeyCode::Enter);
    assert_eq!(t.take_request(), None);
    t.questions.rest();
    press(&mut t, KeyCode::Char('d'));
    assert_eq!(t.take_request(), Some(ViewRequest::DoneInbox { id: "next".to_owned() }));
    // The one the operator dismissed himself leaves the next its keys at once.
    let mut t = view(vec![asked("mine", MINUTE), asked("next", HOUR)]);
    draw(&mut t, 40, 30);
    t.set_questions(&items(vec![
        closed(asked("mine", MINUTE), "dismissed"),
        asked("next", HOUR),
    ]));
    press(&mut t, KeyCode::Char('d'));
    assert_eq!(t.take_request(), Some(ViewRequest::DoneInbox { id: "next".to_owned() }));
}

#[test]
fn a_narrow_column_keeps_the_age_whole() {
    let mut notice = asked("guard", 11 * MINUTE);
    notice.notice = true;
    let mut t = view(vec![notice]);
    assert!(draw(&mut t, 23, 30).contains("command guard · 11m ago"));
    let drawn = draw(&mut t, 21, 30);
    assert_eq!(
        drawn.lines().nth(row_of(&drawn, "command guard")),
        Some("command guard · 11m")
    );
}

#[test]
fn a_question_that_closes_by_itself_leaves_the_yes_of_d() {
    let mut t = view(vec![asked("a", MINUTE), asked("b", HOUR)]);
    draw(&mut t, 40, 30);
    shift_d(&mut t);
    t.set_questions(&items(vec![closed(asked("a", MINUTE), "a day old"), asked("b", HOUR)]));
    assert!(draw(&mut t, 40, 30).contains("Dismiss all 1?"));
    press(&mut t, KeyCode::Char('y'));
    let ids = vec!["b".to_owned()];
    assert_eq!(t.take_request(), Some(ViewRequest::DismissInbox { ids }));
}

#[test]
fn s_is_the_tabs_key_only_when_there_is_something_under_seen() {
    let mut none = view(vec![asked("a", MINUTE)]);
    draw(&mut none, 40, 30);
    assert!(!press(&mut none, KeyCode::Char('s')), "nothing closed");
    let mut some = view(vec![closed(asked("gone", DAY), "dismissed")]);
    draw(&mut some, 40, 30);
    assert!(!some.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)));
    assert!(!draw(&mut some, 40, 30).contains("question gone?"));
}

#[test]
fn hiding_the_closed_ones_or_a_question_key_leaves_the_scroll_where_it_is() {
    let mut first = asked("open", MINUTE);
    first.options = vec!["yes".to_owned(), "no".to_owned()];
    let old = (0..12).map(|n| closed(asked(&format!("old{n}"), DAY + n), "dismissed"));
    // Waiting ones enough that the `seen` line stays below the fold when the closed ones are hidden.
    let waiting = (1..6).map(|n| asked(&format!("more{n}"), HOUR + n));
    let mut t = view(old.chain(waiting).chain([first]).collect());
    draw(&mut t, 40, 12);
    press(&mut t, KeyCode::Char('s'));
    assert!(draw(&mut t, 40, 12).contains("seen · 12"));
    // Back up to the question: a key for it does not jump to the list again.
    for _ in 0..40 {
        press(&mut t, KeyCode::Up);
    }
    draw(&mut t, 40, 12);
    press(&mut t, KeyCode::Right);
    let drawn = draw(&mut t, 40, 12);
    assert!(drawn.contains("Needs you"), "{drawn}");
    press(&mut t, KeyCode::Char('s'));
    let drawn = draw(&mut t, 40, 12);
    assert!(drawn.contains("Needs you"), "hiding does not jump either:\n{drawn}");
}

#[test]
fn a_seen_line_that_fits_exactly_is_whole() {
    let mut t = view(vec![closed(asked("gone", DAY), "dismissed")]);
    let width = u16::try_from("▸ seen · 1 (s shows)".chars().count()).expect("narrow");
    let drawn = draw(&mut t, width, 30);
    assert!(drawn.contains("▸ seen · 1 (s shows)"), "{drawn}");
}

#[test]
fn a_sliver_of_a_column_still_marks_the_picked_option() {
    let mut first = asked("a", MINUTE);
    first.options = vec!["tabs".to_owned(), "spaces".to_owned()];
    let mut t = view(vec![first]);
    let drawn = draw(&mut t, 3, 40);
    assert!(drawn.contains('●'), "{drawn}");
}

#[test]
fn a_click_counts_from_where_the_tab_is_drawn() {
    let mut t = view(vec![closed(asked("gone", DAY), "dismissed")]);
    let area = Rect::new(0, 5, 40, 20);
    let mut buf = Buffer::empty(Rect::new(0, 0, 40, 25));
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: IconMode::Unicode,
    };
    t.render(area, &mut buf, &cx);
    let row = (0..25)
        .find(|y| {
            (0..40)
                .map(|x| buf[(x, *y)].symbol())
                .collect::<String>()
                .contains("seen · 1")
        })
        .expect("the seen line");
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 3,
        row,
        modifiers: KeyModifiers::NONE,
    };
    assert!(t.on_mouse(click, area, Wheel { lines: 1, rows: 1 }));
}

#[test]
fn d_asks_at_once_also_when_the_question_is_scrolled_away() {
    let old = (0..12).map(|n| closed(asked(&format!("old{n}"), DAY + n), "dismissed"));
    let mut t = view(old.chain([asked("open", MINUTE)]).collect());
    draw(&mut t, 40, 8);
    press(&mut t, KeyCode::Char('s'));
    assert!(!draw(&mut t, 40, 8).contains("question open?"));
    shift_d(&mut t);
    press(&mut t, KeyCode::Char('y'));
    let ids = vec!["open".to_owned()];
    assert_eq!(t.take_request(), Some(ViewRequest::DismissInbox { ids }));
}

/// The run that asked ended and took the default while an answer was being written: the rest of the text does not reach
/// the next question as keys, where `d` would dismiss it.
#[test]
fn a_default_taken_while_an_answer_is_written_keeps_the_question_until_sent() {
    let mut first = asked("a", MINUTE);
    first.options = vec!["yes".to_owned(), "no".to_owned()];
    first.default = Some("no".to_owned());
    let mut t = view(vec![first.clone(), asked("b", HOUR)]);
    draw(&mut t, 40, 30);
    press(&mut t, KeyCode::Char('e'));
    press(&mut t, KeyCode::Char('o'));
    let mut taken = first;
    taken.answer = Some("no".to_owned());
    taken.by_default = true;
    t.set_questions(&items(vec![taken, asked("b", HOUR)]));
    press(&mut t, KeyCode::Char('d'));
    assert_eq!(t.take_request(), None, "a letter of the answer");
    press(&mut t, KeyCode::Enter);
    assert_eq!(
        t.take_request(),
        Some(ViewRequest::AnswerQuestion {
            id: "a".to_owned(),
            answer: "od".to_owned()
        })
    );
}

/// A key already on its way when the default is taken does not dismiss the question that moved up.
#[test]
fn a_key_on_its_way_when_a_default_is_taken_does_nothing() {
    let mut first = asked("a", MINUTE);
    first.default = Some("no".to_owned());
    let mut t = view(vec![first.clone(), asked("b", HOUR)]);
    draw(&mut t, 40, 30);
    let mut taken = first;
    taken.answer = Some("no".to_owned());
    taken.by_default = true;
    t.set_questions(&items(vec![taken, asked("b", HOUR)]));
    press(&mut t, KeyCode::Char('d'));
    assert_eq!(t.take_request(), None);
}
