//! Editor behaviour through its public API: keys, paste, submit, history, undo, kill/yank, cursor placement.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers as M};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use spidair_tui::editor::{Editor, History};
use spidair_tui::{Component, Handled, Theme};

fn key(code: KeyCode, m: M) -> KeyEvent {
    KeyEvent::new(code, m)
}

fn press(e: &mut Editor, code: KeyCode) -> Handled {
    e.handle_key(key(code, M::NONE))
}

fn ctrl(e: &mut Editor, c: char) -> Handled {
    e.handle_key(key(KeyCode::Char(c), M::CONTROL))
}

fn alt(e: &mut Editor, code: KeyCode) -> Handled {
    e.handle_key(key(code, M::ALT))
}

fn typed(e: &mut Editor, s: &str) {
    for c in s.chars() {
        if c == '\n' {
            e.handle_key(key(KeyCode::Enter, M::SHIFT));
        } else {
            press(e, KeyCode::Char(c));
        }
    }
}

fn editor(s: &str) -> Editor {
    let mut e = Editor::new();
    typed(&mut e, s);
    e
}

/// Renders at `width` and returns the terminal cursor relative to the area.
fn cursor(e: &mut Editor, width: u16) -> Position {
    let area = Rect::new(0, 0, width, 12);
    let mut buf = Buffer::empty(area);
    e.render(area, &mut buf, &Theme::default());
    let Some(at) = e.cursor(area) else {
        panic!("cursor hidden")
    };
    at
}

#[test]
fn typing_and_horizontal_moves_are_grapheme_aware() {
    let mut e = editor("a中👍🏽b");
    press(&mut e, KeyCode::Left);
    press(&mut e, KeyCode::Left);
    typed(&mut e, "X");
    assert_eq!(e.text(), "a中X👍🏽b");
    press(&mut e, KeyCode::Backspace);
    press(&mut e, KeyCode::Backspace);
    assert_eq!(e.text(), "a👍🏽b");
    press(&mut e, KeyCode::Delete);
    assert_eq!(e.text(), "ab");
    ctrl(&mut e, 'a');
    typed(&mut e, "<");
    ctrl(&mut e, 'e');
    typed(&mut e, ">");
    press(&mut e, KeyCode::Home);
    press(&mut e, KeyCode::Right);
    press(&mut e, KeyCode::Right);
    press(&mut e, KeyCode::Right);
    ctrl(&mut e, 'b');
    typed(&mut e, "|");
    assert_eq!(e.text(), "<a|b>");
    press(&mut e, KeyCode::End);
    assert_eq!(cursor(&mut e, 20), Position::new(5, 1));
}

#[test]
fn cursor_counts_wide_cells() {
    let mut e = editor("中文");
    assert_eq!(cursor(&mut e, 20), Position::new(4, 1));
    assert_eq!(press(&mut e, KeyCode::Esc), Handled::Ignored);
    assert_eq!(press(&mut e, KeyCode::Tab), Handled::Ignored);
    let release = KeyEvent {
        kind: KeyEventKind::Release,
        ..key(KeyCode::Char('x'), M::NONE)
    };
    assert_eq!(e.handle_key(release), Handled::Ignored);
    assert_eq!(e.text(), "中文");
}

#[test]
fn left_and_right_cross_line_ends() {
    let mut e = editor("ab\ncd");
    press(&mut e, KeyCode::Home);
    press(&mut e, KeyCode::Left);
    typed(&mut e, "!");
    press(&mut e, KeyCode::Right);
    press(&mut e, KeyCode::Right);
    typed(&mut e, "?");
    assert_eq!(e.text(), "ab!\nc?d");
}

#[test]
fn up_down_keep_the_display_column() {
    let mut e = editor("abcdef\nx\n中文字符");
    // Cursor at the end of row 3 (col 8); Up to "x" clamps, Up again returns to col 8 -> past "abcdef" -> end.
    press(&mut e, KeyCode::Left);
    press(&mut e, KeyCode::Left); // after 中文 = col 4
    press(&mut e, KeyCode::Up);
    assert_eq!(cursor(&mut e, 20), Position::new(1, 2));
    press(&mut e, KeyCode::Up);
    assert_eq!(cursor(&mut e, 20), Position::new(4, 1));
    press(&mut e, KeyCode::Down);
    press(&mut e, KeyCode::Down);
    typed(&mut e, "|");
    assert_eq!(e.text(), "abcdef\nx\n中文|字符");
    // On the last row Down goes to the line end, on the first row Up to the line start.
    press(&mut e, KeyCode::Down);
    typed(&mut e, "$");
    for _ in 0..3 {
        press(&mut e, KeyCode::Up);
    }
    typed(&mut e, "^");
    assert_eq!(e.text(), "^abcdef\nx\n中文|字符$");
}

#[test]
fn up_down_walk_wrapped_rows() {
    // Width 11 wraps at 10 cells: "aaaa bbbb " / "cccc dddd".
    let mut e = editor("aaaa bbbb cccc dddd");
    assert_eq!(e.height(11), 4);
    assert_eq!(cursor(&mut e, 11), Position::new(9, 2));
    press(&mut e, KeyCode::Up);
    assert_eq!(cursor(&mut e, 11), Position::new(9, 1));
    typed(&mut e, "X");
    assert_eq!(e.text(), "aaaa bbbbX cccc dddd");
    press(&mut e, KeyCode::Down);
    press(&mut e, KeyCode::Left);
    typed(&mut e, "Y");
    assert_eq!(e.text(), "aaaa bbbbX cccc dddYd");
}

#[test]
fn word_moves_and_kills() {
    let mut e = editor("foo bar.baz qux");
    ctrl(&mut e, 'w');
    assert_eq!(e.text(), "foo bar.baz ");
    alt(&mut e, KeyCode::Backspace);
    assert_eq!(e.text(), "foo bar.");
    e.handle_key(key(KeyCode::Left, M::CONTROL));
    e.handle_key(key(KeyCode::Left, M::CONTROL));
    typed(&mut e, "_");
    alt(&mut e, KeyCode::Right);
    typed(&mut e, "|");
    assert_eq!(e.text(), "foo _bar|.");
    alt(&mut e, KeyCode::Char('b'));
    alt(&mut e, KeyCode::Char('b'));
    alt(&mut e, KeyCode::Char('d'));
    assert_eq!(e.text(), "foo |.");
    alt(&mut e, KeyCode::Char('f'));
    typed(&mut e, "!");
    assert_eq!(e.text(), "foo |.!");
    assert_eq!(alt(&mut e, KeyCode::Char('z')), Handled::Ignored);
}

#[test]
fn kill_line_accumulates_and_yanks() {
    let mut e = editor("one two\nthree");
    press(&mut e, KeyCode::Up);
    ctrl(&mut e, 'a');
    ctrl(&mut e, 'k');
    ctrl(&mut e, 'k');
    assert_eq!(e.text(), "three");
    ctrl(&mut e, 'e');
    ctrl(&mut e, 'y');
    assert_eq!(e.text(), "threeone two\n");
    ctrl(&mut e, 'u');
    ctrl(&mut e, 'u');
    assert_eq!(e.text(), "");
    ctrl(&mut e, 'y');
    assert_eq!(e.text(), "threeone two\n");
}

#[test]
fn undo_restores_word_steps() {
    let mut e = editor("hello big world");
    ctrl(&mut e, 'z');
    assert_eq!(e.text(), "hello big");
    ctrl(&mut e, '-');
    assert_eq!(e.text(), "hello");
    ctrl(&mut e, 'w');
    assert_eq!(e.text(), "");
    ctrl(&mut e, '7');
    assert_eq!(e.text(), "hello");
    ctrl(&mut e, '_');
    ctrl(&mut e, 'z');
    assert_eq!(e.text(), "");
}

#[test]
fn ctrl_c_clears_then_ignores() {
    let mut e = editor("draft");
    assert_eq!(ctrl(&mut e, 'c'), Handled::Consumed);
    assert!(e.is_empty());
    assert_eq!(ctrl(&mut e, 'c'), Handled::Ignored);
    assert_eq!(ctrl(&mut e, 'd'), Handled::Ignored);
    ctrl(&mut e, 'z');
    assert_eq!(e.text(), "draft");
    assert_eq!(ctrl(&mut e, 'q'), Handled::Ignored);
}

#[test]
fn enter_submits_and_newline_variants_do_not() {
    let mut e = editor("a");
    e.handle_key(key(KeyCode::Enter, M::SHIFT));
    e.handle_key(key(KeyCode::Enter, M::ALT));
    ctrl(&mut e, 'j');
    typed(&mut e, "b\\");
    press(&mut e, KeyCode::Enter);
    typed(&mut e, "c ");
    assert_eq!(e.take_submit(), None);
    press(&mut e, KeyCode::Enter);
    assert_eq!(e.take_submit().as_deref(), Some("a\n\n\nb\nc"));
    assert_eq!(e.take_submit(), None);
    assert!(e.is_empty());
    press(&mut e, KeyCode::Enter);
    assert_eq!(e.take_submit(), None);
    assert_eq!(e.history().len(), 1);
}

#[test]
fn paste_normalises_and_collapses() {
    let mut e = Editor::new();
    e.handle_paste("x\r\ny\rz\t\u{7}");
    assert_eq!(e.text(), "x\ny\nz    ");
    ctrl(&mut e, 'c');
    let big: Vec<String> = (1..=42).map(|i| format!("line {i}")).collect();
    let big = format!("{}\n", big.join("\n"));
    typed(&mut e, "see ");
    assert_eq!(e.handle_paste(&big), Handled::Consumed);
    assert_eq!(e.text(), "see [paste #1 +43 lines]");
    e.handle_paste(&"y".repeat(20_001));
    assert_eq!(e.text(), "see [paste #1 +43 lines][paste #2 20001 chars]");
    press(&mut e, KeyCode::Backspace);
    assert_eq!(e.text(), "see [paste #1 +43 lines]");
    // Under 25 lines (and 20 000 chars) a paste is shown as it is.
    let small: Vec<String> = (1..=24).map(|i| format!("l{i}")).collect();
    let mut f = Editor::new();
    f.handle_paste(&small.join("\n"));
    assert_eq!(f.text(), small.join("\n"));
    f.handle_paste(&format!("\n{}", small.join("\n")));
    assert_eq!(f.text(), format!("{}[paste #1 +25 lines]", small.join("\n")));
    press(&mut e, KeyCode::Enter);
    assert_eq!(e.take_submit().unwrap(), format!("see {}", big.trim()));
}

#[test]
fn submitted_pastes_are_recorded_in_order() {
    let mut e = Editor::new();
    let big: Vec<String> = (1..=12).map(|i| format!("row {i}")).collect();
    let big = big.join("\n");
    e.handle_paste(&big);
    typed(&mut e, " and ");
    e.handle_paste("small");
    press(&mut e, KeyCode::Enter);
    assert_eq!(e.take_submit().unwrap(), format!("{big} and small"));
    assert_eq!(e.take_submitted_pastes(), vec![big, "small".to_owned()]);
    assert_eq!(e.take_submitted_pastes(), Vec::<String>::new());
}

#[test]
fn submitted_pastes_use_the_inserted_form() {
    let mut e = Editor::new();
    e.handle_paste("a\r\nb\tc\u{7}");
    press(&mut e, KeyCode::Enter);
    assert_eq!(e.take_submit().as_deref(), Some("a\nb    c"));
    assert_eq!(e.take_submitted_pastes(), vec!["a\nb    c".to_owned()]);
}

#[test]
fn pastes_are_recorded_for_the_next_submit_only() {
    let mut e = Editor::new();
    e.handle_paste("first");
    press(&mut e, KeyCode::Enter);
    e.take_submit();
    e.handle_paste("second");
    press(&mut e, KeyCode::Enter);
    assert_eq!(e.take_submitted_pastes(), vec!["second".to_owned()]);
}

#[test]
fn enter_on_empty_text_resets_the_live_pastes() {
    let mut e = Editor::new();
    e.handle_paste("stale");
    ctrl(&mut e, 'c');
    press(&mut e, KeyCode::Enter);
    assert!(e.take_submit().is_none());
    assert_eq!(e.take_submitted_pastes(), vec!["stale".to_owned()]);
    typed(&mut e, "x");
    press(&mut e, KeyCode::Enter);
    assert_eq!(e.take_submit().as_deref(), Some("x"));
    assert_eq!(e.take_submitted_pastes(), Vec::<String>::new());
}

#[test]
fn history_browsing_restores_the_draft() {
    let mut e = Editor::new();
    for p in ["first", "second\nline"] {
        typed(&mut e, p);
        press(&mut e, KeyCode::Enter);
    }
    typed(&mut e, "dra");
    press(&mut e, KeyCode::Left);
    press(&mut e, KeyCode::Up); // not at column 0: line start
    assert_eq!(e.text(), "dra");
    press(&mut e, KeyCode::Up);
    assert_eq!(e.text(), "second\nline");
    press(&mut e, KeyCode::Up); // cursor at the start: still the first row, so older
    assert_eq!(e.text(), "first");
    press(&mut e, KeyCode::Up); // oldest: stays
    assert_eq!(e.text(), "first");
    press(&mut e, KeyCode::Down);
    assert_eq!(e.text(), "second\nline");
    press(&mut e, KeyCode::Down);
    assert_eq!(e.text(), "dra");
    typed(&mut e, "!");
    assert_eq!(e.text(), "!dra");
    press(&mut e, KeyCode::Down); // not browsing: line end
    typed(&mut e, "ft");
    assert_eq!(e.text(), "!draft");
    // Typing while browsing keeps the entry as new text.
    ctrl(&mut e, 'c');
    press(&mut e, KeyCode::Up);
    typed(&mut e, "x");
    press(&mut e, KeyCode::Down);
    assert_eq!(e.text(), "xsecond\nline");
}

#[test]
fn history_add_load_save() {
    let mut h = History::default();
    assert!(h.is_empty());
    for t in ["a", "a", "  ", "b \"q\"\nc", "a"] {
        h.add(t);
    }
    assert_eq!(h.len(), 3);
    assert_eq!(h.get(0), Some("a"));
    assert_eq!(h.get(1), Some("b \"q\"\nc"));
    assert_eq!(h.get(3), None);
    let dir = std::env::temp_dir().join(format!("spidair-editor-history-{}", std::process::id()));
    let path = dir.join("sub/history.jsonl");
    assert!(History::load(&path).unwrap().is_empty());
    h.save(&path).unwrap();
    let mut raw = std::fs::read_to_string(&path).unwrap();
    assert_eq!(raw.lines().count(), 3);
    raw.push_str("not json\n");
    std::fs::write(&path, raw).unwrap();
    assert_eq!(History::load(&path).unwrap(), h);
    assert!(History::load(&dir).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
    for i in 0..600 {
        h.add(&i.to_string());
    }
    assert_eq!(h.len(), 500);
    assert_eq!(h.get(499), Some("100"));
    let mut e = Editor::new();
    *e.history_mut() = h;
    press(&mut e, KeyCode::Up);
    assert_eq!(e.text(), "599");
}

#[test]
fn set_text_is_undoable() {
    let mut e = editor("old");
    e.set_text("new\ntext");
    typed(&mut e, "!");
    assert_eq!(e.text(), "new\ntext!");
    ctrl(&mut e, 'z');
    ctrl(&mut e, 'z');
    assert_eq!(e.text(), "old");
}
