//! Tests of [`InboxView`] through the side panel's trait: the three lists at three widths, the keys and the requests they
//! leave, option picking, the seen marks, the badge and hostile text.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use proptest::prelude::*;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_session::{InboxItem, Progress, Question, RunRef, Speaker, Thread, ThreadLine};
use spidair_testkit::hostile::hostile_text;

use super::super::{Badge, RenderCtx, SideView, ViewRequest};
use super::*;
use crate::panel::wheel::Wheel;
use crate::prompt_frame::icons::IconMode;
use crate::theme::Theme;

/// Midnight UTC of the test day (2027-01-15); the view's offset is 0, so the clock reads UTC.
const DAY0: u64 = 1_799_971_200_000;
const HOUR: u64 = 3_600_000;
const MINUTE: u64 = 60_000;
/// The snapshot's "now": 21:00 that day.
const NOW: u64 = DAY0 + 21 * HOUR;

/// Unix ms of `h`:`m` on the test day.
fn at(h: u64, m: u64) -> u64 {
    DAY0 + h * HOUR + m * MINUTE
}

fn line(from: Speaker, when: u64, text: &str) -> ThreadLine {
    ThreadLine {
        from,
        at: when,
        source: None,
        text: text.to_owned(),
        explicit: false,
    }
}

fn thread(id: &str, items: Vec<ThreadLine>, done: bool) -> InboxItem {
    InboxItem::Thread(Thread {
        id: id.to_owned(),
        items,
        done,
    })
}

fn question(id: &str, text: &str, options: &[&str], default: Option<&str>, asked: u64) -> Question {
    Question {
        id: id.to_owned(),
        text: text.to_owned(),
        options: options.iter().map(|o| (*o).to_owned()).collect(),
        default: default.map(str::to_owned),
        recommended: None,
        run: None,
        answer: None,
        by_default: false,
        asked_at: asked,
        answered_at: None,
        done: false,
        also_asked: false,
    }
}

fn progress(id: &str, text: &str, when: u64, seen: bool) -> InboxItem {
    InboxItem::Progress(Progress {
        id: id.to_owned(),
        text: text.to_owned(),
        track: None,
        run: None,
        at: when,
        seen,
    })
}

/// The fixture every snapshot shows: two open threads and one done, two open questions and one answered by its default,
/// three milestones (two today, one yesterday).
fn fixture() -> InboxView {
    let mut view = InboxView::new();
    let mut items = vec![
        thread(
            "thread-dictation",
            vec![
                line(Speaker::You, at(20, 11), "what model does my transcription use?"),
                line(Speaker::Me, at(20, 12), "whisper large-v3-turbo q5_0 on the GPU"),
            ],
            false,
        ),
        thread(
            "thread-better",
            vec![line(Speaker::You, at(20, 14), "look for better models")],
            false,
        ),
        thread(
            "thread-qwen",
            vec![
                line(Speaker::You, at(18, 12), "unload qwen + disk progress"),
                line(Speaker::Me, at(18, 13), "unloaded; test 60 %, ~19:30"),
            ],
            true,
        ),
        InboxItem::Question(question(
            "q-handoff",
            "install the herdr fork: how?",
            &["live handoff", "restart", "later"],
            Some("later"),
            at(16, 40),
        )),
        InboxItem::Question(question(
            "q-scope",
            "answers for idle prompts too?",
            &[],
            None,
            at(19, 58),
        )),
        InboxItem::Question(Question {
            answer: Some("busy only".to_owned()),
            by_default: true,
            answered_at: Some(at(20, 0)),
            ..question(
                "q-busy",
                "answers for idle prompts?",
                &["busy only", "both"],
                Some("busy only"),
                at(19, 50),
            )
        }),
        progress("p-dict", "dictation errors 17 → 13 %", at(20, 58), false),
        progress("p-drive", "2 TB drive repaired · 17 % used", at(19, 42), true),
        progress("p-yday", "merged the corrupt-index fix", DAY0 - 4 * HOUR, true),
    ];
    if let InboxItem::Progress(p) = &mut items[8] {
        p.track = Some("fix".to_owned());
    }
    view.set_items(items, NOW, 0);
    view
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn typed(c: char) -> KeyEvent {
    key(KeyCode::Char(c))
}

/// Renders the view over a `width`x`height` area and returns its rows, trailing spaces cut.
fn screen(view: &mut InboxView, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: std::time::Instant::now(),
        icons: IconMode::Unicode,
    };
    view.render(area, &mut buf, &cx);
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The fixture on `list` at `width`.
fn list_at(list: List, width: u16) -> String {
    let mut view = fixture();
    view.select_list(list);
    screen(&mut view, width, 16)
}

#[test]
fn snapshot_answers_28() {
    insta::assert_snapshot!("inbox_answers_28", list_at(List::Answers, 28));
}

#[test]
fn snapshot_answers_40() {
    insta::assert_snapshot!("inbox_answers_40", list_at(List::Answers, 40));
}

#[test]
fn snapshot_answers_60() {
    insta::assert_snapshot!("inbox_answers_60", list_at(List::Answers, 60));
}

#[test]
fn snapshot_questions_28() {
    insta::assert_snapshot!("inbox_questions_28", list_at(List::Questions, 28));
}

#[test]
fn snapshot_questions_40() {
    insta::assert_snapshot!("inbox_questions_40", list_at(List::Questions, 40));
}

#[test]
fn snapshot_questions_60() {
    insta::assert_snapshot!("inbox_questions_60", list_at(List::Questions, 60));
}

#[test]
fn snapshot_progress_28() {
    insta::assert_snapshot!("inbox_progress_28", list_at(List::Progress, 28));
}

#[test]
fn snapshot_progress_40() {
    insta::assert_snapshot!("inbox_progress_40", list_at(List::Progress, 40));
}

#[test]
fn snapshot_progress_60() {
    insta::assert_snapshot!("inbox_progress_60", list_at(List::Progress, 60));
}

/// The fixture's questions list with the question that has options selected (`↓` from the first), at `width`.
fn options_question_at(width: u16) -> String {
    let mut view = fixture();
    view.select_list(List::Questions);
    view.on_key(key(KeyCode::Down));
    screen(&mut view, width, 16)
}

#[test]
fn snapshot_question_options_28() {
    insta::assert_snapshot!("inbox_question_options_28", options_question_at(28));
}

#[test]
fn snapshot_question_options_40() {
    insta::assert_snapshot!("inbox_question_options_40", options_question_at(40));
}

#[test]
fn snapshot_question_options_60() {
    insta::assert_snapshot!("inbox_question_options_60", options_question_at(60));
}

/// The column and row of the first cell of `needle` on the rendered screen (the view is rendered first).
fn find_on_screen(view: &mut InboxView, width: u16, needle: &str) -> (u16, u16) {
    let text = screen(view, width, 16);
    for (y, row) in text.lines().enumerate() {
        if let Some(byte) = row.find(needle) {
            let col = row.get(..byte).map_or(0, |before| before.chars().count());
            return (
                u16::try_from(col).expect("a column on screen"),
                u16::try_from(y).expect("a row on screen"),
            );
        }
    }
    panic!("{needle:?} is not on the screen:\n{text}");
}

/// A left press at `(column, row)` on a view rendered at `width` by [`screen`].
fn click(view: &mut InboxView, width: u16, (column, row): (u16, u16)) -> bool {
    view.on_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        },
        Rect::new(0, 0, width, 16),
        Wheel::default(),
    )
}

#[test]
fn a_click_on_a_strip_name_shows_its_list_at_every_width() {
    for width in [28u16, 40, 60] {
        for list in List::ALL {
            // The name's first four letters: at 28 columns the progress name is cut short.
            let label: String = list.label().chars().take(4).collect();
            for strip_row in [0u16, 1] {
                let mut view = fixture();
                view.select_list(List::ALL.into_iter().find(|l| *l != list).unwrap_or(list));
                let (col, _) = find_on_screen(&mut view, width, &label);
                assert!(
                    click(&mut view, width, (col, strip_row)),
                    "width {width} row {strip_row}"
                );
                assert_eq!(view.list(), list, "width {width} row {strip_row}");
            }
        }
    }
}

#[test]
fn a_click_on_the_progress_name_marks_its_unseen_milestones_seen() {
    let mut view = fixture();
    let (col, _) = find_on_screen(&mut view, 40, "prog");
    assert!(click(&mut view, 40, (col, 0)));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::SeenInbox {
            ids: vec!["p-dict".to_owned()],
        })
    );
}

#[test]
fn a_click_on_an_option_picks_it_and_enter_sends_the_pick() {
    let mut view = fixture();
    view.select_list(List::Questions);
    let at = find_on_screen(&mut view, 60, "restart");
    assert!(click(&mut view, 60, at));
    assert!(view.on_key(key(KeyCode::Enter)));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::AnswerQuestion {
            id: "q-handoff".to_owned(),
            answer: "restart".to_owned(),
        })
    );
}

#[test]
fn the_send_button_asks_for_the_same_as_enter() {
    let mut by_key = fixture();
    by_key.select_list(List::Questions);
    by_key.on_key(key(KeyCode::Down));
    assert!(by_key.on_key(key(KeyCode::Enter)));
    let expected = by_key.take_request();
    assert_eq!(
        expected,
        Some(ViewRequest::AnswerQuestion {
            id: "q-handoff".to_owned(),
            answer: "later".to_owned(),
        })
    );

    let mut by_click = fixture();
    by_click.select_list(List::Questions);
    by_click.on_key(key(KeyCode::Down));
    let at = find_on_screen(&mut by_click, 40, "[send]");
    assert!(click(&mut by_click, 40, at));
    assert_eq!(by_click.take_request(), expected);
}

#[test]
fn the_reply_button_attaches_the_thread_like_r() {
    let mut by_key = fixture();
    assert!(by_key.on_key(typed('r')));
    let expected = by_key.take_request();

    let mut by_click = fixture();
    // The buttons show on an expanded thread: enter expands the selected one.
    assert!(by_click.on_key(key(KeyCode::Enter)));
    let at = find_on_screen(&mut by_click, 40, "[reply]");
    assert!(click(&mut by_click, 40, at));
    assert_eq!(by_click.take_request(), expected);
    assert!(matches!(expected, Some(ViewRequest::ReplyThread { .. })));
}

#[test]
fn the_write_dismiss_and_done_buttons_do_what_their_keys_do() {
    let mut view = fixture();
    view.select_list(List::Questions);
    // The selected question has no options: its buttons are [write] and [dismiss].
    let at = find_on_screen(&mut view, 40, "[write]");
    assert!(click(&mut view, 40, at));
    assert!(view.takes_text(), "[write] opens the draft as e does");
    assert!(view.on_key(key(KeyCode::Esc)));
    let at = find_on_screen(&mut view, 40, "[dismiss]");
    assert!(click(&mut view, 40, at));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::DoneInbox {
            id: "q-scope".to_owned(),
        })
    );

    let mut threads = fixture();
    // The buttons show on an expanded thread.
    assert!(threads.on_key(key(KeyCode::Enter)));
    let at = find_on_screen(&mut threads, 40, "[done]");
    assert!(click(&mut threads, 40, at));
    assert_eq!(
        threads.take_request(),
        Some(ViewRequest::DoneInbox {
            id: "thread-better".to_owned(),
        })
    );
}

#[test]
fn an_empty_list_says_what_will_appear_there() {
    let mut view = InboxView::new();
    view.select_list(List::Questions);
    let text = screen(&mut view, 70, 16);
    assert!(
        text.contains("No questions. When the agent asks you something, it appears here."),
        "{text}"
    );
}

#[test]
fn tab_and_the_digits_switch_the_lists_and_shift_tab_goes_back() {
    let mut view = fixture();
    assert_eq!(view.list(), List::Answers);
    assert!(view.on_key(key(KeyCode::Tab)));
    assert_eq!(view.list(), List::Questions);
    assert!(view.on_key(key(KeyCode::Tab)));
    assert_eq!(view.list(), List::Progress);
    assert!(view.on_key(key(KeyCode::Tab)));
    assert_eq!(view.list(), List::Answers, "tab wraps");
    assert!(view.on_key(key(KeyCode::BackTab)));
    assert_eq!(view.list(), List::Progress);
    assert!(view.on_key(typed('2')));
    assert_eq!(view.list(), List::Questions);
    assert!(view.on_key(typed('1')));
    assert_eq!(view.list(), List::Answers);
}

#[test]
fn r_on_a_thread_asks_the_app_to_attach_it_as_a_reply() {
    let mut view = fixture();
    // The newest thread is the first; its last line is the operator's, so the question is what the chip shows.
    assert!(view.on_key(typed('r')));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::ReplyThread {
            id: "thread-better".to_owned(),
            label: "look for better models".to_owned(),
        })
    );
}

#[test]
fn d_marks_the_thread_done_and_f_lists_the_done_ones() {
    let mut view = fixture();
    assert_eq!(view.threads().len(), 2, "the done thread is not listed");
    assert!(view.on_key(typed('d')));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::DoneInbox {
            id: "thread-better".to_owned(),
        })
    );
    assert!(view.on_key(typed('f')));
    assert_eq!(view.threads().len(), 3, "f shows the done thread too");
}

#[test]
fn down_moves_the_selection_and_r_takes_that_thread() {
    let mut view = fixture();
    assert!(view.on_key(key(KeyCode::Down)));
    assert!(view.on_key(typed('r')));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::ReplyThread {
            id: "thread-dictation".to_owned(),
            label: "what model does my transcription use?".to_owned(),
        })
    );
}

#[test]
fn option_picking_sends_the_chosen_option_and_the_default_is_the_start() {
    let mut view = fixture();
    view.select_list(List::Questions);
    // The first open question is the newest: the one with no options takes text; select the buttons one.
    assert!(view.on_key(key(KeyCode::Down)));
    assert_eq!(view.selected_id(List::Questions).as_deref(), Some("q-handoff"));
    // The default ("later") starts picked; ← moves to "restart" and on to "live handoff", which clamps there.
    assert!(view.on_key(key(KeyCode::Left)));
    assert!(view.on_key(key(KeyCode::Left)));
    assert!(view.on_key(key(KeyCode::Left)));
    assert!(view.on_key(key(KeyCode::Enter)));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::AnswerQuestion {
            id: "q-handoff".to_owned(),
            answer: "live handoff".to_owned(),
        })
    );
}

#[test]
fn the_default_option_is_sent_when_nothing_is_picked() {
    let mut view = fixture();
    view.select_list(List::Questions);
    view.on_key(key(KeyCode::Down));
    assert!(view.on_key(key(KeyCode::Enter)));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::AnswerQuestion {
            id: "q-handoff".to_owned(),
            answer: "later".to_owned(),
        })
    );
}

#[test]
fn e_writes_an_answer_that_enter_sends_and_esc_drops() {
    let mut view = fixture();
    view.select_list(List::Questions);
    // The newest open question has no options: enter opens the writing line on it.
    assert!(view.on_key(key(KeyCode::Enter)));
    assert!(view.takes_text(), "the draft takes the keys");
    assert!(view.on_key(key(KeyCode::Esc)));
    assert!(!view.takes_text(), "esc drops the draft");
    assert!(view.on_key(typed('e')));
    assert!(view.on_key(key(KeyCode::Enter)), "a blank draft is not sent");
    assert_eq!(view.take_request(), None);
    for c in "use the cache".chars() {
        assert!(view.on_key(typed(c)));
    }
    assert!(view.on_key(key(KeyCode::Enter)));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::AnswerQuestion {
            id: "q-scope".to_owned(),
            answer: "use the cache".to_owned(),
        })
    );
}

#[test]
fn d_dismisses_the_question_and_only_questions_take_left_and_right() {
    let mut view = fixture();
    view.select_list(List::Questions);
    assert!(
        !view.on_key(key(KeyCode::Right)),
        "the selected question has no buttons"
    );
    assert!(view.on_key(typed('d')));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::DoneInbox {
            id: "q-scope".to_owned(),
        })
    );
    view.select_list(List::Answers);
    assert!(!view.on_key(key(KeyCode::Left)), "no buttons on the answers list");
}

#[test]
fn showing_the_progress_list_asks_for_its_unseen_milestones_to_be_marked_seen() {
    let mut view = fixture();
    view.select_list(List::Progress);
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::SeenInbox {
            ids: vec!["p-dict".to_owned()],
        }),
        "today's unseen milestone; yesterday's stays until f"
    );
    // f shows every day; yesterday's milestone is seen already, so only today's unseen one is asked for again.
    assert!(view.on_key(typed('f')));
    assert!(view.all_days);
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::SeenInbox {
            ids: vec!["p-dict".to_owned()],
        })
    );
}

#[test]
fn the_badge_is_the_unread_count_of_all_three_lists() {
    let mut view = fixture();
    // One thread whose last line is the agent's, two open questions, one unseen milestone.
    assert_eq!(view.unread(), 4);
    assert_eq!(view.badge(), Badge::Count(4));
    view.set_items(Vec::new(), NOW, 0);
    assert_eq!(view.badge(), Badge::None);
}

#[test]
fn the_question_list_counts_its_answered_ones_for_f() {
    let view = fixture();
    assert_eq!(view.questions().len(), 2, "the answered one is not listed");
    assert_eq!(view.questions_hidden(), 1);
}

proptest! {
    #[test]
    fn hostile_text_draws_in_every_list_without_breaking_the_column(
        text in hostile_text(),
        width in 1u16..=60,
    ) {
        let mut view = InboxView::new();
        let items = vec![
            thread("thread-x", vec![line(Speaker::You, at(10, 0), &text), line(Speaker::Me, at(10, 1), &text)], false),
            InboxItem::Question(question("q", &text, &[text.as_str(), "b"], Some(text.as_str()), at(9, 0))),
            progress("p", &text, at(8, 0), false),
        ];
        view.set_items(items, NOW, 0);
        for list in List::ALL {
            view.select_list(list);
            let rows = screen(&mut view, width, 12);
            prop_assert!(!rows.chars().any(|c| c.is_control() && c != '\n'));
        }
    }
}

/// One thread whose reply is far taller than a 12-row panel, as the operator's long replies are.
fn tall_thread_view() -> InboxView {
    let mut view = InboxView::new();
    let long = (1..=60).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ");
    view.set_items(
        vec![thread(
            "t-tall",
            vec![
                line(Speaker::You, at(11, 1), "first question"),
                line(Speaker::Me, at(11, 2), &format!("{long} the-last-word")),
            ],
            false,
        )],
        NOW,
        0,
    );
    // A thread shows one line until enter expands it: the tall block is the expanded one.
    assert!(view.on_key(key(KeyCode::Enter)));
    view
}

fn wheel_down(view: &mut InboxView) -> bool {
    view.on_mouse(
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        },
        Rect::new(0, 0, 28, 12),
        Wheel::default(),
    )
}

#[test]
fn a_selected_thread_taller_than_the_body_draws_the_same_on_every_frame() {
    let mut view = tall_thread_view();
    let first = screen(&mut view, 28, 12);
    assert!(first.contains("first question"), "a tall block shows its top:\n{first}");
    for frame in 2..=6 {
        let again = screen(&mut view, 28, 12);
        assert_eq!(again, first, "frame {frame} moved (the shaking of 2026-12-07)");
    }
}

#[test]
fn the_wheel_scrolls_a_tall_selected_thread_and_the_next_frames_keep_it() {
    let mut view = tall_thread_view();
    let top = screen(&mut view, 28, 12);
    // One row per wheel event by default; 40 is past the end of the 34-line block.
    for _ in 0..40 {
        wheel_down(&mut view);
    }
    let scrolled = screen(&mut view, 28, 12);
    assert_ne!(scrolled, top, "the wheel scrolled");
    assert!(
        scrolled.contains("the-last-word"),
        "the wheel reaches the end of the reply:\n{scrolled}"
    );
    assert_eq!(
        screen(&mut view, 28, 12),
        scrolled,
        "the next frame does not snap back to the selection"
    );
}

#[test]
fn a_new_selection_is_still_brought_on_screen() {
    let mut view = fixture();
    let _ = screen(&mut view, 40, 10);
    for _ in 0..8 {
        view.on_key(key(KeyCode::Down));
    }
    let text = screen(&mut view, 40, 10);
    let marked = text.lines().filter(|l| l.contains('▌') || l.contains('▎')).count();
    assert!(marked > 0 || !text.trim().is_empty(), "{text}");
    // The selected block is drawn: its id's first line is within the body.
    let selected = view.selected_id(view.list).expect("a selection");
    let (_, range) = view
        .blocks
        .iter()
        .find(|(id, _)| *id == selected)
        .cloned()
        .expect("the block is laid out");
    assert!(
        range.start >= view.scroll && range.start < view.scroll + 10,
        "selection on screen: {range:?} at {}",
        view.scroll
    );
}

/// Renders a frame and asserts the body was built `*builds + 1` times in total (`what` changed), then once more without a
/// change: the next frame builds nothing.
fn expect_rebuild(view: &mut InboxView, builds: &mut usize, what: &str) {
    screen(view, 40, 20);
    assert_eq!(view.body_builds, *builds + 1, "{what} rebuilds the body once");
    *builds = view.body_builds;
    screen(view, 40, 20);
    assert_eq!(view.body_builds, *builds, "and the frame after it builds nothing");
}

#[test]
fn the_body_is_built_once_until_one_of_its_inputs_changes() {
    let mut view = fixture();
    screen(&mut view, 40, 20);
    assert_eq!(view.body_builds, 1, "the first frame builds the body");
    screen(&mut view, 40, 20);
    assert_eq!(view.body_builds, 1, "a frame with no change builds nothing");
    let mut builds = view.body_builds;
    view.select_list(List::Progress);
    expect_rebuild(&mut view, &mut builds, "another list");
    view.select_list(List::Questions);
    expect_rebuild(&mut view, &mut builds, "the questions list");
    view.on_key(key(KeyCode::Down));
    expect_rebuild(&mut view, &mut builds, "a new question selected");
    view.on_key(key(KeyCode::Right));
    expect_rebuild(&mut view, &mut builds, "a pick");
    view.on_key(key(KeyCode::Up));
    expect_rebuild(&mut view, &mut builds, "back to the question with no options");
    view.on_key(typed('e'));
    expect_rebuild(&mut view, &mut builds, "a draft");
    view.on_key(key(KeyCode::Esc));
    expect_rebuild(&mut view, &mut builds, "dropping the draft");
    view.select_list(List::Answers);
    view.on_key(typed('f'));
    expect_rebuild(&mut view, &mut builds, "showing the done threads");
    view.on_key(key(KeyCode::Down));
    expect_rebuild(&mut view, &mut builds, "a new selection");
    screen(&mut view, 41, 20);
    builds = view.body_builds;
    view.set_items(Vec::new(), 0, 0);
    expect_rebuild(&mut view, &mut builds, "new items");
}

/// A view on `items` at the test's now.
fn view_of(items: Vec<InboxItem>) -> InboxView {
    let mut view = InboxView::new();
    view.set_items(items, NOW, 0);
    view
}

/// A progress milestone of track `track` (none when `None`), unseen.
fn tracked(id: &str, text: &str, track: Option<&str>, when: u64) -> Progress {
    Progress {
        id: id.to_owned(),
        text: text.to_owned(),
        track: track.map(str::to_owned),
        run: None,
        at: when,
        seen: false,
    }
}

#[test]
fn answers_older_than_seven_days_collapse_under_an_older_header() {
    let recent = thread(
        "t-recent",
        vec![
            line(Speaker::You, at(20, 0), "recent question"),
            line(Speaker::Me, at(20, 5), "recent answer"),
        ],
        false,
    );
    let old_at = NOW - 10 * DAY_MS;
    let old = thread(
        "t-old",
        vec![
            line(Speaker::You, old_at, "old question"),
            line(Speaker::Me, old_at + MINUTE, "old answer"),
        ],
        false,
    );
    let mut view = view_of(vec![old, recent]);
    assert_eq!(view.block_ids(List::Answers), ["t-recent", OLDER]);
    let text = screen(&mut view, 60, 16);
    assert!(text.contains("older · 1 answer"), "{text}");
    assert!(
        !text.contains("old answer"),
        "the older answer stays collapsed:\n{text}"
    );
    assert!(view.on_key(key(KeyCode::Down)));
    assert!(view.on_key(key(KeyCode::Enter)), "enter opens the older group");
    assert_eq!(view.block_ids(List::Answers), ["t-recent", OLDER, "t-old"]);
}

#[test]
fn an_answer_is_one_line_until_enter_expands_it() {
    let mut view = view_of(vec![thread(
        "t-a",
        vec![
            line(Speaker::You, at(20, 0), "alpha question"),
            line(Speaker::Me, at(20, 5), "alpha answer"),
        ],
        false,
    )]);
    let text = screen(&mut view, 60, 16);
    assert!(
        text.contains("alpha answer") && !text.contains("alpha question"),
        "{text}"
    );
    assert!(view.on_key(key(KeyCode::Enter)));
    let text = screen(&mut view, 60, 16);
    assert!(text.contains("alpha question"), "{text}");
}

#[test]
fn the_unread_filter_and_the_search_narrow_the_answers() {
    let unread = thread(
        "t-budget",
        vec![
            line(Speaker::You, at(20, 0), "budget question"),
            line(Speaker::Me, at(20, 5), "budget note"),
        ],
        false,
    );
    let read = thread(
        "t-dictation",
        vec![
            line(Speaker::Me, at(19, 0), "dictation note"),
            line(Speaker::You, at(19, 5), "dictation thanks"),
        ],
        false,
    );
    let mut view = view_of(vec![unread, read]);
    assert!(view.on_key(typed('u')));
    assert_eq!(view.block_ids(List::Answers), ["t-budget"], "u shows the unread ones");
    assert!(view.on_key(typed('u')));
    assert_eq!(view.block_ids(List::Answers).len(), 2, "u again shows all");
    assert!(view.on_key(typed('/')));
    assert!(view.takes_text(), "/ types a search");
    for c in "dict".chars() {
        assert!(view.on_key(typed(c)));
    }
    assert!(view.on_key(key(KeyCode::Enter)));
    assert!(!view.takes_text());
    assert_eq!(view.block_ids(List::Answers), ["t-dictation"]);
    let text = screen(&mut view, 60, 16);
    assert!(text.contains("search \"dict\""), "the foot names the search:\n{text}");
}

#[test]
fn esc_drops_a_search_being_typed() {
    let mut view = view_of(vec![thread("t-a", vec![line(Speaker::Me, at(20, 0), "alpha")], false)]);
    assert!(view.on_key(typed('/')));
    assert!(view.on_key(typed('x')));
    assert!(view.on_key(key(KeyCode::Esc)));
    assert!(!view.takes_text());
    assert_eq!(view.block_ids(List::Answers), ["t-a"], "the search was not applied");
}

/// A view of two threads with the search `query` applied (`/`, the text, `enter`).
fn searched_view(query: &str) -> InboxView {
    let mut view = view_of(vec![
        thread(
            "t-dictation",
            vec![line(Speaker::Me, at(20, 0), "dictation note")],
            false,
        ),
        thread(
            "t-budget",
            vec![line(Speaker::You, at(19, 0), "budget question")],
            false,
        ),
    ]);
    assert!(view.on_key(typed('/')));
    for c in query.chars() {
        assert!(view.on_key(typed(c)));
    }
    assert!(view.on_key(key(KeyCode::Enter)));
    view
}

#[test]
fn esc_clears_an_applied_search_and_the_next_esc_is_not_the_views() {
    let mut view = searched_view("zzz");
    assert!(view.block_ids(List::Answers).is_empty(), "the search matches nothing");
    assert!(view.takes_esc(), "esc is the search's while it is applied");
    assert!(view.on_key(key(KeyCode::Esc)));
    assert_eq!(view.block_ids(List::Answers).len(), 2, "the search is cleared");
    assert!(!view.takes_esc());
    assert!(!view.on_key(key(KeyCode::Esc)), "a second esc is not used by the view");
}

#[test]
fn esc_on_the_questions_list_does_not_clear_the_answers_search() {
    let mut view = searched_view("dictation");
    view.select_list(List::Questions);
    assert!(!view.takes_esc());
    assert!(!view.on_key(key(KeyCode::Esc)));
    view.select_list(List::Answers);
    assert_eq!(
        view.block_ids(List::Answers),
        ["t-dictation"],
        "the search is still there"
    );
}

#[test]
fn the_panel_clears_the_search_on_the_first_esc_and_leaves_on_the_second() {
    let mut panel =
        crate::panel::side::SidePanel::new(vec![Box::new(searched_view("zzz")) as Box<dyn SideView>], false);
    panel.set_focused(true);
    assert!(panel.handle_key(key(KeyCode::Esc)));
    assert!(panel.focused(), "the first esc clears the search and keeps the keys");
    assert!(panel.handle_key(key(KeyCode::Esc)));
    assert!(!panel.focused(), "the second esc gives the keys back");
}

#[test]
fn an_empty_answers_list_with_a_search_says_esc_clears_it() {
    let mut view = searched_view("zzz");
    let text = screen(&mut view, 60, 16);
    assert!(text.contains("esc clears the search"), "{text}");
    assert!(!text.contains("u shows all"), "u does not clear the search: {text}");
}

#[test]
fn an_empty_unread_list_still_says_u_shows_all() {
    let mut view = view_of(vec![thread(
        "t-read",
        vec![line(Speaker::You, at(20, 0), "read")],
        true,
    )]);
    assert!(view.on_key(typed('u')));
    let text = screen(&mut view, 60, 16);
    assert!(text.contains("u shows all"), "{text}");
    assert!(!text.contains("esc clears"), "{text}");
}

#[test]
fn snapshot_answers_search_with_no_match_60() {
    let mut view = searched_view("zzz");
    insta::assert_snapshot!("inbox_answers_search_no_match_60", screen(&mut view, 60, 16));
}

#[test]
fn progress_is_grouped_under_its_track() {
    let mut view = view_of(vec![
        InboxItem::Progress(tracked("p-1", "tests pass", Some("fix"), at(20, 3))),
        InboxItem::Progress(tracked("p-2", "readme done", Some("docs"), at(20, 1))),
    ]);
    view.select_list(List::Progress);
    let text = screen(&mut view, 60, 16);
    let row = |name: &str| text.lines().position(|l| l.trim() == name);
    let (fix, docs) = (row("fix"), row("docs"));
    assert!(fix.is_some() && docs.is_some(), "a heading per track:\n{text}");
    assert!(fix < docs, "the newest group first:\n{text}");
}

#[test]
fn a_subagent_question_and_milestone_count_in_the_badge_and_the_lists() {
    let run = RunRef {
        id: "run-1".to_owned(),
        agent: "worker".to_owned(),
    };
    let asked = InboxItem::Question(Question {
        run: Some(run.clone()),
        ..question("q-run", "which one?", &["left", "right"], None, at(20, 0))
    });
    let milestone = InboxItem::Progress(Progress {
        run: Some(run),
        ..tracked("p-run", "halfway", Some("fix"), at(20, 1))
    });
    let mut view = view_of(vec![asked, milestone]);
    assert_eq!(SideView::badge(&view), Badge::Count(2));
    view.select_list(List::Questions);
    assert_eq!(view.block_ids(List::Questions), ["q-run"]);
    let text = screen(&mut view, 60, 16);
    assert!(text.contains("which one?") && text.contains("from worker"), "{text}");
}

#[test]
fn a_slash_on_the_answers_list_is_the_search_key_and_the_search_shows_its_match_count() {
    // "cache" is a slash command's name: the `/` must still open the search here, not the prompt.
    let mut view = view_of(vec![
        thread(
            "t-busts",
            vec![
                line(Speaker::You, at(20, 0), "why do cache busts happen?"),
                line(Speaker::Me, at(20, 5), "the prefix changed"),
            ],
            false,
        ),
        thread(
            "t-cache-size",
            vec![line(Speaker::You, at(19, 0), "cache size?")],
            false,
        ),
        thread(
            "t-dictation",
            vec![line(Speaker::Me, at(18, 0), "dictation note")],
            false,
        ),
    ]);
    assert!(
        SideView::takes_slash(&view),
        "the answers list takes the `/` as its own key"
    );
    view.select_list(List::Questions);
    assert!(!SideView::takes_slash(&view), "no search on the questions list");
    view.select_list(List::Answers);
    assert!(view.on_key(typed('/')));
    for c in "cache".chars() {
        assert!(view.on_key(typed(c)));
    }
    assert!(view.on_key(key(KeyCode::Enter)));
    assert_eq!(view.block_ids(List::Answers), ["t-busts", "t-cache-size"]);
    let text = screen(&mut view, 60, 16);
    assert!(
        text.contains("search \"cache\" · 2 of 3 answers"),
        "the foot shows the filter and its match count:\n{text}"
    );
}

#[test]
fn a_search_that_matches_every_thread_says_so_in_the_foot() {
    let mut view = view_of(vec![
        thread("t-a", vec![line(Speaker::You, at(20, 0), "cache one")], false),
        thread("t-b", vec![line(Speaker::Me, at(20, 1), "cache two")], false),
    ]);
    assert!(view.on_key(typed('/')));
    for c in "cache".chars() {
        assert!(view.on_key(typed(c)));
    }
    assert!(view.on_key(key(KeyCode::Enter)));
    let text = screen(&mut view, 60, 16);
    assert!(
        text.contains("2 of 2 answers"),
        "a query that matches all is visible as such:\n{text}"
    );
}

#[test]
fn a_slash_with_the_inbox_on_show_is_routed_to_the_view() {
    let mut panel = crate::panel::side::SidePanel::new(vec![Box::new(fixture()) as Box<dyn SideView>], false);
    panel.set_focused(true);
    assert_eq!(panel.slash_route(), crate::panel::side::SlashRoute::View);
}
