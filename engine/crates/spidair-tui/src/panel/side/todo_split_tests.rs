//! Tests of the split Todo tab as a view: whole frames (text and colours) at the sizes where its layout changes, and its
//! keys, pointer and timers one at a time.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use insta::assert_snapshot;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use spidair_session::{InboxItem, Question};
use spidair_todo::{Change, RemindersFile, TodoItem, TodoState, TodoStatus};

use super::*;
use crate::theme::Theme;

const LONG: &str = "Call the bank about the new card before Friday and ask about the old one";

struct Tab {
    view: TodoView,
    file: RemindersFile,
    now: Instant,
    dir: tempfile::TempDir,
}

/// A view on a reminders file holding `texts`, the list's `steps` todo items beside it.
fn tab(texts: &[&str], steps: u64) -> Tab {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = RemindersFile::in_dir(dir.path());
    for text in texts {
        file.change(&Change::Add((*text).to_owned())).expect("added");
    }
    let mut view = TodoView::default();
    // The frames say how old a question is.
    view.set_clock(3 * 60 * 60 * 1000 + 1);
    view.set_reminders(file.clone());
    if steps > 0 {
        view.set_state(TodoState {
            items: (1..=steps)
                .map(|id| TodoItem {
                    id,
                    text: format!("step {id}"),
                    status: TodoStatus::Pending,
                })
                .collect(),
            next_id: steps + 1,
        });
    }
    Tab {
        view,
        file,
        now: Instant::now(),
        dir,
    }
}

fn question(options: usize) -> InboxItem {
    InboxItem::Question(Question {
        id: "q".into(),
        text: "Which one?".into(),
        run: None,
        options: (1..=options).map(|n| format!("option {n}")).collect(),
        default: None,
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

/// The letter of a cell's colour: the theme's token it is drawn in.
fn colour(theme: &Theme, fg: Color) -> char {
    [
        (Token::Accent, 'a'),
        (Token::Muted, 'm'),
        (Token::Dim, 'd'),
        (Token::Text, 't'),
        (Token::Error, 'e'),
        (Token::Success, 's'),
        (Token::BorderMuted, 'b'),
    ]
    .into_iter()
    .find(|(token, _)| theme.color(*token) == fg)
    .map_or('.', |(_, letter)| letter)
}

/// The mark of a cell: its colour's letter, `x` for struck text, a capital (`#` for no colour) on the selection.
fn mark(theme: &Theme, fg: Color, modifier: Modifier, selected: bool) -> char {
    let letter = if modifier.contains(Modifier::CROSSED_OUT) {
        'x'
    } else {
        colour(theme, fg)
    };
    match (selected, letter) {
        (false, _) => letter,
        (true, '.') => '#',
        (true, _) => letter.to_ascii_uppercase(),
    }
}

/// The frame as text, each row followed by its colours: a capital on the selection's background, `x` for struck text.
fn frame(buf: &Buffer) -> String {
    let theme = Theme::default();
    let selected = theme.bg(Token::SelectedBg).bg;
    let mut out = String::new();
    for y in 0..buf.area.height {
        let text: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
        let colours: String = (0..buf.area.width)
            .map(|x| {
                let cell = &buf[(x, y)];
                mark(&theme, cell.fg, cell.modifier, Some(cell.bg) == selected)
            })
            .collect();
        // The error names the file, whose temporary path differs by run and by system: only its place is compared.
        if colours.starts_with('e') {
            out.push_str("|<the error>|\n");
        } else {
            writeln!(out, "|{text}|\n:{colours}:").expect("a string");
        }
    }
    out
}

impl Tab {
    fn draw(&mut self, width: u16, height: u16) -> Buffer {
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        let theme = Theme::default();
        let cx = RenderCtx {
            theme: &theme,
            low_motion: true,
            now: self.now,
            icons: IconMode::Unicode,
        };
        self.view.render(area, &mut buf, &cx);
        buf
    }

    fn frame(&mut self, width: u16, height: u16) -> String {
        frame(&self.draw(width, height))
    }

    /// The row of the lower pane's rule on a `width` x `height` screen.
    fn rule(&mut self, width: u16, height: u16) -> Option<u16> {
        let buf = self.draw(width, height);
        (0..height).find(|y| {
            let row: String = (0..width).map(|x| buf[(x, *y)].symbol()).collect();
            row.starts_with("─ Agent")
        })
    }

    fn text(&mut self, width: u16, height: u16) -> String {
        let buf = self.draw(width, height);
        (0..height)
            .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(&mut self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        self.view.on_key(KeyEvent::new(code, modifiers))
    }

    fn key(&mut self, code: KeyCode) -> bool {
        self.press(code, KeyModifiers::NONE)
    }

    fn letters(&mut self, text: &str) {
        for c in text.chars() {
            self.key(KeyCode::Char(c));
        }
    }

    fn mouse(&mut self, kind: MouseEventKind, column: u16, row: u16) -> bool {
        let ev = MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let wheel = Wheel { lines: 1, rows: 1 };
        self.view.on_mouse(ev, Rect::default(), wheel)
    }

    fn click(&mut self, column: u16, row: u16) -> bool {
        self.mouse(MouseEventKind::Down(MouseButton::Left), column, row)
    }

    fn pane(&self) -> Option<&'static str> {
        SideView::pane(&self.view)
    }

    /// The pane, the foot's words, whether `esc` is the tab's, and whether it keeps every key.
    fn keys_state(&self) -> (Option<&'static str>, Option<&'static str>, bool, bool) {
        let view = &self.view;
        (
            self.pane(),
            SideView::foot_hint(view),
            SideView::takes_esc(view),
            view.modal(),
        )
    }

    fn saved(&self) -> Vec<String> {
        let list = self.file.load().expect("reads");
        list.ordered().iter().map(|r| r.text.clone()).collect()
    }
}

#[test]
fn split_frame_with_open_and_done_reminders_and_a_todo_list() {
    let mut t = tab(&["buy milk", LONG, "water the plants"], 3);
    t.draw(30, 18);
    t.key(KeyCode::Char('j'));
    t.draw(30, 18);
    t.key(KeyCode::Char('x'));
    t.key(KeyCode::Char('j'));
    assert_snapshot!("split_open_and_done", t.frame(30, 18));
}

#[test]
fn split_frame_while_a_new_one_is_typed() {
    let mut t = tab(&["buy milk"], 0);
    t.draw(30, 16);
    t.key(KeyCode::Char('a'));
    t.letters("a new reminder long enough to wrap twice over");
    assert_snapshot!("split_typing_new", t.frame(30, 16));
}

#[test]
fn split_frame_while_a_long_one_is_edited() {
    let mut t = tab(&["buy milk", LONG, "other"], 0);
    t.draw(30, 16);
    t.key(KeyCode::Char('j'));
    t.key(KeyCode::Enter);
    assert_snapshot!("split_editing", t.frame(30, 16));
}

#[test]
fn split_frame_with_a_delete_armed() {
    let mut t = tab(&["buy milk", "call the bank", "water"], 0);
    t.draw(30, 12);
    t.key(KeyCode::Char('j'));
    t.key(KeyCode::Char('d'));
    assert_snapshot!("split_delete_armed", t.frame(30, 12));
}

#[test]
fn split_frame_of_an_empty_list_and_of_a_broken_file() {
    let mut t = tab(&[], 0);
    assert_snapshot!("split_empty", t.frame(30, 14));
    std::fs::write(t.file.path(), "not a list").expect("write");
    let mut t2 = Tab {
        view: TodoView::default(),
        file: t.file.clone(),
        now: t.now,
        dir: t.dir,
    };
    t2.view.set_reminders(t2.file.clone());
    assert_snapshot!("split_broken", t2.frame(30, 14));
    // Little room: the add row and a row of the error stay.
    assert_snapshot!("split_broken_small", t2.frame(30, 8));
}

#[test]
fn split_frame_with_a_question_and_the_lower_pane_in_use() {
    let mut t = tab(&["one", "two", "three", "four", "five", "six"], 2);
    t.view.set_questions(&[question(5)]);
    assert_snapshot!("split_question", t.frame(30, 18));
    t.key(KeyCode::Tab);
    SideView::cycle_pane(&mut t.view, true);
    assert_snapshot!("split_question_reminders", t.frame(30, 18));
}

#[test]
fn split_frames_at_the_smallest_sizes() {
    let mut t = tab(&["buy milk", "other"], 3);
    // Seven rows: a legend and both panes; six: one pane, the one with the keys.
    assert_snapshot!("split_7_rows", t.frame(30, 7));
    assert_snapshot!("one_pane_6_rows", t.frame(30, 6));
    SideView::cycle_pane(&mut t.view, true);
    assert_snapshot!("one_pane_6_rows_agent", t.frame(30, 6));
    assert_snapshot!("narrow_4", t.frame(4, 8));
}

#[test]
fn the_heading_says_the_counts_only_where_they_fit() {
    let mut t = tab(&["one", "two"], 0);
    t.draw(40, 10);
    t.key(KeyCode::Char(' '));
    let heading = |t: &mut Tab, width: u16| t.text(width, 10).lines().next().map(str::to_owned);
    // " Reminders" is ten columns and "1 open · 1 done" fifteen: a column must stay between them.
    assert_eq!(heading(&mut t, 26).as_deref(), Some(" Reminders 1 open · 1 done"));
    assert_eq!(heading(&mut t, 25).as_deref(), Some(" Reminders               "));
}

#[test]
fn a_typed_text_takes_another_row_exactly_when_it_needs_one() {
    let mut t = tab(&[], 0);
    t.key(KeyCode::Char('a'));
    // At 20 columns the text has 15: fourteen letters and the cursor fill the first row.
    let rows_used = |t: &mut Tab| {
        let text = t.text(20, 16);
        let nothing = text
            .lines()
            .position(|l| l.contains("no reminders yet"))
            .expect("the empty line");
        nothing - 1
    };
    for _ in 0..14 {
        t.key(KeyCode::Char('x'));
    }
    assert_eq!(rows_used(&mut t), 1);
    t.key(KeyCode::Char('x'));
    assert_eq!(rows_used(&mut t), 2);
}

#[test]
fn a_very_long_text_scrolls_with_its_cursor() {
    let mut t = tab(&[], 0);
    t.draw(20, 20);
    t.key(KeyCode::Char('a'));
    for word in 0..30 {
        t.letters(&format!("w{word} "));
        t.draw(20, 20);
    }
    let text = t.text(20, 20);
    assert!(text.contains("w29"), "the cursor's row is shown:\n{text}");
    assert!(!text.contains("w0 "), "the start has scrolled off:\n{text}");
}

#[test]
fn a_text_that_fits_again_is_shown_from_its_start() {
    let mut t = tab(&[LONG], 0);
    // Too short for the whole text: it scrolls to the cursor.
    t.draw(20, 6);
    t.key(KeyCode::Char('e'));
    t.draw(20, 6);
    t.key(KeyCode::Char('!'));
    t.draw(20, 6);
    let text = t.text(20, 20);
    assert!(text.contains("Call the"), "{text}");
    assert!(text.contains("old one!"), "{text}");
}

#[test]
fn the_selection_stays_in_view_and_a_long_one_shows_its_start() {
    let texts: Vec<String> = (0..12).map(|n| format!("item {n}")).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let mut t = tab(&texts, 0);
    t.draw(30, 12);
    t.key(KeyCode::Char('G'));
    let at_end = t.text(30, 12);
    assert_snapshot!("scrolled_to_the_end", at_end);
    t.key(KeyCode::Char('k'));
    // The same rows, whichever of them the selection's bar is on.
    let rows = |text: &str| {
        text.replace('▎', " ")
            .lines()
            .skip(2)
            .take(3)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        rows(&t.text(30, 12)),
        rows(&at_end),
        "a move inside the window does not scroll"
    );
    t.key(KeyCode::Char('g'));
    assert!(t.text(30, 12).contains("item 0"));
    // A reminder taller than the pane shows its first row.
    let tall = format!("start {}", "word ".repeat(60));
    let mut t = tab(&["a", "b", &tall], 0);
    t.draw(20, 9);
    t.key(KeyCode::Char('G'));
    let text = t.text(20, 9);
    assert!(text.contains("start"), "{text}");
}

#[test]
fn the_wheel_scrolls_the_pane_under_the_pointer() {
    let texts: Vec<String> = (0..12).map(|n| format!("item {n}")).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let mut t = tab(&texts, 20);
    let first = t.text(30, 20);
    let rule = t.rule(30, 20).expect("a rule");
    assert!(t.mouse(MouseEventKind::ScrollDown, 5, 3));
    let after = t.text(30, 20);
    assert!(after.contains("item 9") || !after.contains("item 0 "), "{after}");
    assert_ne!(first.lines().nth(2), after.lines().nth(2), "the reminders moved");
    assert_eq!(
        first.lines().nth(usize::from(rule) + 2),
        after.lines().nth(usize::from(rule) + 2)
    );
    assert!(t.mouse(MouseEventKind::ScrollUp, 5, 3));
    assert_eq!(t.text(30, 20), first);
    assert!(t.mouse(MouseEventKind::ScrollDown, 5, rule + 2));
    let after = t.text(30, 20);
    assert_eq!(first.lines().nth(2), after.lines().nth(2), "the reminders stayed");
    assert_ne!(
        first.lines().nth(usize::from(rule) + 2),
        after.lines().nth(usize::from(rule) + 2)
    );
    assert!(t.mouse(MouseEventKind::ScrollUp, 5, rule + 2));
    assert_eq!(t.text(30, 20), first);
}

#[test]
fn the_wheel_moves_no_keys_and_a_release_without_a_drag_is_nobodys() {
    let mut t = tab(&["one"], 2);
    let rule = t.rule(30, 20).expect("a rule");
    t.mouse(MouseEventKind::ScrollDown, 5, rule + 2);
    assert_eq!(t.pane(), Some("reminders"));
    assert!(!t.mouse(MouseEventKind::Up(MouseButton::Left), 5, 3));
    assert!(!t.mouse(MouseEventKind::Up(MouseButton::Left), 5, rule + 2));
    assert!(!t.mouse(MouseEventKind::Moved, 5, rule + 2));
}

#[test]
fn a_click_gives_its_pane_the_keys() {
    let mut t = tab(&["one"], 2);
    let rule = t.rule(30, 20).expect("a rule");
    assert!(t.click(5, rule + 2));
    assert_eq!(t.pane(), Some("agent"));
    t.mouse(MouseEventKind::ScrollDown, 5, 2);
    assert_eq!(t.pane(), Some("agent"), "the wheel moves no keys");
    t.click(8, 2);
    assert_eq!(t.pane(), Some("reminders"));
}

#[test]
fn only_a_press_on_the_rule_starts_a_drag_and_the_release_ends_it() {
    let mut t = tab(&["one"], 2);
    let rule = t.rule(30, 20).expect("a rule");
    let ev = |row| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 4,
        row,
        modifiers: KeyModifiers::NONE,
    };
    assert!(t.view.grabs_press(ev(rule), Rect::default()));
    assert!(!t.view.grabs_press(ev(rule - 1), Rect::default()));
    // A drag without a press on the rule moves nothing.
    t.mouse(MouseEventKind::Drag(MouseButton::Left), 4, 5);
    assert_eq!(t.rule(30, 20), Some(rule));
    t.click(4, rule);
    assert_snapshot!("rule_grabbed", t.frame(30, 20));
    t.mouse(MouseEventKind::Drag(MouseButton::Left), 4, 6);
    assert_eq!(t.rule(30, 20), Some(6));
    assert!(t.mouse(MouseEventKind::Up(MouseButton::Left), 4, 6));
    t.mouse(MouseEventKind::Drag(MouseButton::Left), 4, 12);
    assert_eq!(t.rule(30, 20), Some(6), "the release ended it");
}

#[test]
fn alt_shift_arrows_move_the_rule_and_plain_ones_do_not() {
    let mut t = tab(&["one", "two"], 2);
    let rule = t.rule(30, 24).expect("a rule");
    assert!(t.key(KeyCode::Down));
    assert_eq!(t.rule(30, 24), Some(rule), "a plain arrow moves the selection");
    let both = KeyModifiers::ALT | KeyModifiers::SHIFT;
    t.press(KeyCode::Down, both);
    let down = t.rule(30, 24).expect("a rule");
    t.press(KeyCode::Up, both);
    t.press(KeyCode::Up, both);
    let up = t.rule(30, 24).expect("a rule");
    assert!(up < down, "{up} {down}");
}

#[test]
fn a_question_gets_the_rows_it_needs_until_the_rule_is_moved() {
    let mut t = tab(&["one"], 0);
    t.view.set_questions(&[question(8)]);
    assert!(t.text(30, 20).contains("option 8"), "{}", t.text(30, 20));
    t.press(KeyCode::Down, KeyModifiers::ALT | KeyModifiers::SHIFT);
    assert!(!t.text(30, 20).contains("option 8"), "the operator's share holds");
}

#[test]
fn the_keys_name_the_pane_and_the_way_out() {
    let mut t = tab(&["one"], 2);
    t.draw(30, 20);
    assert_eq!(
        t.keys_state(),
        (Some("reminders"), Some("esc back · ? keys"), false, false)
    );
    assert_eq!(t.view.key_help(), REMINDER_KEYS);
    t.key(KeyCode::Char('d'));
    assert!(SideView::takes_esc(&t.view), "an armed delete takes esc");
    assert!(t.key(KeyCode::Esc));
    assert!(!SideView::takes_esc(&t.view));
    assert!(!t.key(KeyCode::Esc), "nothing left to take esc for");
    t.key(KeyCode::Char('a'));
    assert_eq!(t.keys_state(), (Some("typing"), Some("esc closes it"), true, true));
    assert!(SideView::cycle_pane(&mut t.view, true));
    assert_eq!(t.pane(), Some("typing"), "tab stays while something is typed");
    // A click below takes the keys away from the row, which stays open.
    let rule = t.rule(30, 20).expect("a rule");
    t.click(5, rule + 2);
    assert_eq!(t.keys_state(), (Some("agent"), Some("esc back · ? keys"), false, false));
    assert_eq!(t.view.key_help(), AGENT_KEYS);
}

#[test]
fn the_keys_start_over_when_the_tab_loses_them_unless_a_row_is_open() {
    let mut t = tab(&["one"], 2);
    t.draw(30, 20);
    t.key(KeyCode::Char('a'));
    let rule = t.rule(30, 20).expect("a rule");
    t.click(5, rule + 2);
    t.view.lost_focus();
    assert_eq!(t.pane(), Some("agent"), "the choice stays while a row is open");
    t.click(8, 2);
    t.key(KeyCode::Esc);
    SideView::cycle_pane(&mut t.view, true);
    assert_eq!(t.pane(), Some("agent"));
    t.view.lost_focus();
    assert_eq!(t.pane(), Some("reminders"), "the keys start over");
}

#[test]
fn a_tab_without_a_reminders_file_has_no_panes() {
    let mut alone = TodoView::default();
    assert_eq!((SideView::pane(&alone), SideView::foot_hint(&alone)), (None, None));
    assert_eq!(alone.key_help(), []);
    assert!(!SideView::cycle_pane(&mut alone, true));
}

#[test]
fn a_typed_answer_keeps_tab_and_the_panels_own_foot() {
    let mut t = tab(&["one"], 0);
    t.view.set_questions(&[question(0)]);
    t.draw(30, 20);
    t.key(KeyCode::Char('e'));
    assert!(SideView::takes_esc(&t.view) && SideView::takes_text(&t.view));
    assert_eq!(SideView::foot_hint(&t.view), None);
    assert!(SideView::cycle_pane(&mut t.view, true));
    assert_eq!(t.pane(), Some("agent"), "tab does not leave a typed answer");
}

#[test]
fn losing_the_keys_drops_an_armed_delete() {
    let mut t = tab(&["one"], 0);
    t.draw(30, 12);
    t.key(KeyCode::Char('d'));
    t.view.lost_focus();
    t.key(KeyCode::Char('d'));
    assert_eq!(t.saved(), ["one"], "armed again, not deleted");
}

#[test]
fn a_move_drops_an_armed_delete() {
    let mut t = tab(&["one", "two"], 0);
    t.draw(30, 12);
    t.letters("djkd");
    assert_eq!(t.saved(), ["one", "two"]);
    assert!(t.press(KeyCode::Delete, KeyModifiers::NONE));
    assert_eq!(t.saved(), ["two"]);
}

#[test]
fn after_a_delete_or_a_check_the_selection_stays_in_its_place() {
    let mut t = tab(&["a1", "b2", "c3", "d4"], 0);
    t.draw(30, 16);
    t.letters("jdd");
    assert_eq!(t.saved(), ["a1", "c3", "d4"]);
    t.letters("dd");
    assert_eq!(t.saved(), ["a1", "d4"], "the one that moved into its place");
    t.letters("k ");
    t.letters("dd");
    assert_eq!(t.saved(), ["a1"], "d4 took a1's place and was deleted");
}

#[test]
fn the_keys_move_and_edit_what_is_selected() {
    let mut t = tab(&["a1", "b2", "c3"], 0);
    t.draw(30, 16);
    t.letters("jj");
    t.key(KeyCode::Up);
    t.letters("e!");
    t.key(KeyCode::Enter);
    assert_eq!(t.saved(), ["a1", "b2!", "c3"]);
    t.letters("Ge?");
    t.key(KeyCode::Enter);
    assert_eq!(t.saved(), ["a1", "b2!", "c3?"]);
    t.letters("g");
    assert!(!t.key(KeyCode::Char('e')), "nothing to edit on the add row");
    assert!(!t.key(KeyCode::Char('d')), "nothing to delete there");
    assert!(!t.press(KeyCode::Char('a'), KeyModifiers::CONTROL));
    assert!(!t.press(KeyCode::Char('a'), KeyModifiers::ALT));
    assert_eq!(t.pane(), Some("reminders"), "no row was opened");
}

#[test]
fn tab_in_the_row_types_nothing() {
    let mut t = tab(&["a1"], 0);
    t.draw(30, 16);
    t.key(KeyCode::Enter);
    assert!(t.key(KeyCode::Tab));
    assert!(t.key(KeyCode::BackTab));
    t.letters("z");
    t.key(KeyCode::Enter);
    assert_eq!(t.saved(), ["a1z"]);
}

#[cfg(unix)]
#[test]
fn a_save_of_the_same_text_writes_nothing() {
    use std::os::unix::fs::MetadataExt;
    let mut t = tab(&["a1"], 0);
    t.draw(30, 16);
    let before = std::fs::metadata(t.file.path()).expect("meta").ino();
    t.key(KeyCode::Enter);
    t.key(KeyCode::Enter);
    assert_eq!(std::fs::metadata(t.file.path()).expect("meta").ino(), before);
}

#[test]
fn a_click_on_the_row_being_typed_leaves_it_open() {
    let mut t = tab(&["a1", "b2"], 0);
    t.draw(30, 16);
    t.letters("e");
    assert!(t.click(10, 2));
    assert_eq!(t.pane(), Some("typing"));
    // On the add row: the same for a new one.
    t.key(KeyCode::Esc);
    t.letters("a");
    t.draw(30, 16);
    t.click(10, 1);
    assert_eq!(t.pane(), Some("typing"));
}

#[test]
fn a_second_click_edits_only_the_same_reminder_and_soon() {
    let mut t = tab(&["a1", "b2"], 0);
    t.draw(30, 16);
    t.click(8, 2);
    t.click(8, 3);
    assert_eq!(t.pane(), Some("reminders"), "another reminder is no double click");
    t.view.reminders.on_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 8,
            row: 3,
            modifiers: KeyModifiers::NONE,
        },
        1,
        Instant::now() + Duration::from_secs(2),
    );
    assert_eq!(t.pane(), Some("reminders"), "too late");
}

#[test]
fn the_file_is_looked_at_once_a_second_while_the_tab_is_shown() {
    let mut t = tab(&["a1"], 0);
    let now = Instant::now();
    assert_eq!(t.view.deadline_shown(now, false), None);
    assert_eq!(t.view.deadline_shown(now, true), Some(now));
    assert!(!t.view.tick_shown(now, true), "nothing changed");
    assert_eq!(t.view.deadline_shown(now, true), Some(now + Duration::from_secs(1)));
    t.file.change(&Change::Add("b2".into())).expect("added");
    assert!(!t.view.tick_shown(now + Duration::from_secs(5), false), "hidden");
    assert!(!t.view.tick_shown(now + Duration::from_millis(999), true), "too soon");
    assert!(t.view.tick_shown(now + Duration::from_secs(1), true));
    assert!(t.text(30, 16).contains("b2"));
    // The same list written again is nothing to draw.
    let same = std::fs::read_to_string(t.file.path()).expect("read");
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(t.file.path(), format!("{same}\n")).expect("write");
    assert!(!t.view.tick_shown(now + Duration::from_secs(3), true));
    let alone = TodoView::default();
    assert_eq!(alone.deadline_shown(now, true), None);
}

#[test]
fn a_reminder_deleted_elsewhere_drops_the_selection_and_the_arm() {
    let mut t = tab(&["a1", "b2"], 0);
    t.draw(30, 16);
    t.key(KeyCode::Char('d'));
    assert!(SideView::takes_esc(&t.view));
    t.file.change(&Change::Remove(1)).expect("removed");
    assert!(t.view.tick_shown(Instant::now(), true));
    assert!(!SideView::takes_esc(&t.view), "the arm went with it");
    assert!(t.text(30, 16).contains("enter add"), "the add row is selected");
}

#[test]
fn the_legend_keeps_whole_keys() {
    let keys = || vec![(1, "aaaa"), (3, "cccc"), (2, "bbbb")];
    assert_eq!(fit(keys(), 18), "aaaa · cccc · bbbb");
    assert_eq!(fit(keys(), 17), "aaaa · bbbb");
    assert_eq!(fit(keys(), 11), "aaaa · bbbb");
    assert_eq!(fit(keys(), 10), "aaaa");
    assert_eq!(fit(keys(), 1), "aaaa", "one key is never dropped");
    assert_eq!(fit(Vec::new(), 1), "");
}

/// Draws the view into `area` of a screen full of `#` and returns the cells outside `area` that are not `#` any more.
fn spilt(t: &mut Tab, area: Rect) -> Vec<(u16, u16)> {
    let screen = Rect::new(0, 0, area.right() + 8, area.bottom() + 8);
    let mut buf = Buffer::empty(screen);
    for y in 0..screen.height {
        buf.set_string(
            0,
            y,
            "#".repeat(usize::from(screen.width)),
            ratatui::style::Style::default(),
        );
    }
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: t.now,
        icons: IconMode::Unicode,
    };
    t.view.render(area, &mut buf, &cx);
    (0..screen.height)
        .flat_map(|y| (0..screen.width).map(move |x| (x, y)))
        .filter(|(x, y)| !area.contains(ratatui::layout::Position::new(*x, *y)) && buf[(*x, *y)].symbol() != "#")
        .collect()
}

/// Nothing is drawn outside the tab's area, whatever is open in it.
#[test]
fn nothing_is_drawn_outside_the_tab() {
    let texts: Vec<String> = (0..9).map(|n| format!("{n} {LONG}")).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    for (width, height) in [(12, 9), (16, 12), (30, 8)] {
        let area = Rect::new(3, 2, width, height);
        let mut t = tab(&texts, 4);
        assert_eq!(spilt(&mut t, area), [], "the list at {width}x{height}");
        t.key(KeyCode::Char('a'));
        t.letters(LONG);
        assert_eq!(spilt(&mut t, area), [], "a new one typed at {width}x{height}");
        t.key(KeyCode::Esc);
        t.letters("je");
        assert_eq!(spilt(&mut t, area), [], "an edit at {width}x{height}");
        t.key(KeyCode::Esc);
        std::fs::write(t.file.path(), "not a list").expect("write");
        t.view.reminders.reload();
        assert_eq!(spilt(&mut t, area), [], "an error at {width}x{height}");
    }
}

#[test]
fn split_frame_of_a_list_that_stopped_reading() {
    let texts: Vec<String> = (0..9).map(|n| format!("item {n}")).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let mut t = tab(&texts, 2);
    std::fs::write(t.file.path(), "not a list").expect("write");
    t.view.reminders.reload();
    assert_snapshot!("split_stopped_reading", t.frame(30, 16));
}

#[test]
fn split_frame_with_done_ones_under_the_edited_one() {
    let mut t = tab(&["buy milk", "other", "third"], 0);
    t.draw(30, 14);
    t.letters("Gx");
    t.letters("g");
    t.key(KeyCode::Down);
    t.key(KeyCode::Enter);
    assert_snapshot!("split_editing_above_done", t.frame(30, 14));
}

#[test]
fn the_lower_pane_scrolls_to_its_last_item() {
    let mut t = tab(&["one"], 20);
    let rule = t.rule(30, 16).expect("a rule");
    for _ in 0..40 {
        t.mouse(MouseEventKind::ScrollDown, 5, rule + 2);
    }
    let text = t.text(30, 16);
    assert!(text.contains("step 20"), "{text}");
}

#[test]
fn split_frame_while_a_text_longer_than_the_input_is_edited() {
    let long = format!("start {} end", "word ".repeat(24));
    let mut t = tab(&["buy milk", &long, "after it"], 0);
    t.draw(24, 22);
    t.letters("j");
    t.key(KeyCode::Enter);
    t.draw(24, 22);
    t.key(KeyCode::Left);
    assert_snapshot!("split_editing_longer_than_the_input", t.frame(24, 22));
}

#[test]
fn the_foot_says_esc_keeps_them_only_while_d_waits_in_the_agents_pane() {
    let mut t = tab(&["one"], 0);
    t.view.set_questions(&[question(0)]);
    let area = Rect::new(0, 0, 40, 30);
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: t.now,
        icons: IconMode::Unicode,
    };
    t.view.render(area, &mut Buffer::empty(area), &cx);
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    assert_eq!(t.view.foot_hint(), Some("esc back · ? keys"));
    t.view.on_key(key(KeyCode::Char('D')));
    assert_eq!(t.view.foot_hint(), Some("esc keeps them"));
    t.view.on_key(key(KeyCode::Esc));
    assert_eq!(t.view.foot_hint(), Some("esc back · ? keys"));
}
