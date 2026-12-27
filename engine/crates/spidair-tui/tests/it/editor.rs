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
    // Two line ends in a row are two, whatever their bytes.
    e.handle_paste("a\r\n\r\nb\r\rc\n\nd");
    assert_eq!(e.text(), "a\n\nb\n\nc\n\nd");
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
fn no_way_into_the_prompt_keeps_a_control_character() {
    let hostile = "a\tb\n\u{7}\u{1b}[1mc\0\u{7f}\u{9b}";
    let clean = "a\tb\n[1mc";
    let mut e = Editor::new();
    e.set_text(hostile);
    assert_eq!(
        e.text(),
        clean,
        "a text put there (a draft, a queued message, a dialog's line)"
    );
    let mut e = Editor::new();
    e.insert_text(hostile);
    assert_eq!(e.text(), clean, "an inserted text (a file's path, a reference line)");
    let mut e = Editor::new();
    e.history_mut().add(hostile);
    press(&mut e, KeyCode::Up);
    assert_eq!(e.text(), clean, "a prompt recalled from an older session");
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
    assert_eq!(
        e.take_submitted_pastes(),
        Vec::<String>::new(),
        "a deleted paste is none of the prompt's"
    );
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
    assert_eq!((h.len(), h.is_empty()), (3, false));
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

/// A paste big enough to collapse into a marker: one line of `c`.
fn big(c: &str) -> String {
    c.repeat(20_001)
}

/// What Enter submits.
fn submitted(e: &mut Editor) -> String {
    press(e, KeyCode::Enter);
    e.take_submit().unwrap_or_default()
}

/// A marker cut and yanked twice stands for its paste both times, also after one copy is deleted: deleting it used to drop
/// the paste, and the other copy was sent as the words `[paste #1 20001 chars]`.
#[test]
fn a_marker_yanked_twice_keeps_its_paste_when_one_copy_is_deleted() {
    let mut e = Editor::new();
    e.handle_paste(&big("y"));
    ctrl(&mut e, 'u');
    ctrl(&mut e, 'y');
    ctrl(&mut e, 'y');
    assert_eq!(e.text(), "[paste #1 20001 chars][paste #1 20001 chars]");
    press(&mut e, KeyCode::Backspace);
    assert_eq!(e.text(), "[paste #1 20001 chars]");
    assert_eq!(submitted(&mut e), big("y"));
}

/// A key press that deletes.
type Delete = fn(&mut Editor);

/// The word and character deletes take a marker whole, as Backspace does: a part of one is not a marker, so its paste was
/// lost and the stump was sent.
#[test]
fn a_delete_next_to_a_marker_takes_all_of_it() {
    let after: [(&str, Delete); 3] = [
        ("ctrl+w", |e| {
            ctrl(e, 'w');
        }),
        ("alt+backspace", |e| {
            alt(e, KeyCode::Backspace);
        }),
        ("backspace", |e| {
            press(e, KeyCode::Backspace);
        }),
    ];
    for (name, delete) in after {
        let mut e = editor("see ");
        e.handle_paste(&big("y"));
        delete(&mut e);
        assert_eq!(e.text(), "see ", "{name} after a marker");
    }
    let before: [(&str, Delete); 2] = [
        ("delete", |e| {
            press(e, KeyCode::Delete);
        }),
        ("alt+d", |e| {
            alt(e, KeyCode::Char('d'));
        }),
    ];
    for (name, delete) in before {
        let mut e = Editor::new();
        e.handle_paste(&big("y"));
        typed(&mut e, " end");
        ctrl(&mut e, 'a');
        delete(&mut e);
        assert_eq!(e.text(), " end", "{name} before a marker");
    }
    let mut e = editor("see ");
    e.insert_image("/tmp/a.png", None);
    typed(&mut e, " ");
    ctrl(&mut e, 'w');
    assert_eq!(e.text(), "see ", "ctrl+w skips the space and takes the image marker");
    ctrl(&mut e, 'y');
    assert_eq!(
        submitted(&mut e),
        "see /tmp/a.png",
        "the yanked marker is the image again"
    );
}

/// Pasted text that holds the words of another paste's marker is sent as it was pasted.
#[test]
fn a_marker_inside_a_pasted_text_is_not_expanded() {
    let mut e = Editor::new();
    let first = format!("see [paste #2 20001 chars] {}", big("y"));
    e.handle_paste(&first);
    e.handle_paste(&big("z"));
    assert_eq!(submitted(&mut e), format!("{first}{}", big("z")));
}

/// A marker cut from one prompt and yanked into a later one still stands for its paste, not for the later prompt's.
#[test]
fn a_marker_yanked_after_a_submit_is_its_own_paste() {
    let mut e = Editor::new();
    e.handle_paste(&big("y"));
    ctrl(&mut e, 'u');
    typed(&mut e, "other");
    assert_eq!(submitted(&mut e), "other");
    e.handle_paste(&big("z"));
    ctrl(&mut e, 'a');
    ctrl(&mut e, 'y');
    assert_eq!(submitted(&mut e), format!("{}{}", big("y"), big("z")));
}

/// A cut marker is its paste again when the paste itself was undone in between.
#[test]
fn a_marker_yanked_after_undo_keeps_its_paste() {
    let mut e = Editor::new();
    e.handle_paste(&big("y"));
    ctrl(&mut e, 'u');
    ctrl(&mut e, 'z');
    ctrl(&mut e, 'z');
    assert_eq!(e.text(), "", "the cut and the paste are undone");
    e.handle_paste(&big("z"));
    ctrl(&mut e, 'y');
    assert_eq!(submitted(&mut e), format!("{}{}", big("z"), big("y")));
}

/// Down brings a newer prompt back with the cursor at its end; Up from there is still the older prompt.
#[test]
fn up_from_the_end_of_a_recalled_prompt_goes_on_to_the_older_one() {
    let mut e = Editor::new();
    for p in ["first", "second", "third"] {
        e.history_mut().add(p);
    }
    press(&mut e, KeyCode::Up);
    press(&mut e, KeyCode::Up);
    assert_eq!(e.text(), "second");
    press(&mut e, KeyCode::Down);
    assert_eq!((e.text().as_str(), e.cursor_offset()), ("third", 5));
    press(&mut e, KeyCode::Up);
    assert_eq!(e.text(), "second");
}

#[test]
fn a_paste_of_exactly_twenty_thousand_characters_is_shown_as_it_is() {
    let mut e = Editor::new();
    e.handle_paste(&"y".repeat(20_000));
    assert_eq!(e.text(), "y".repeat(20_000));
}

/// paste-file's `minLines` sets how many lines collapse a paste.
#[test]
fn the_collapse_setting_is_the_line_count_that_makes_a_marker() {
    let mut e = Editor::new();
    e.set_collapse_lines(3);
    e.handle_paste("a\nb");
    assert_eq!(e.text(), "a\nb");
    e.handle_paste("c\nd\ne");
    assert_eq!(e.text(), "a\nb[paste #1 +3 lines]");
}

/// The message names an image by its path as a word, so the text and the paste next to its marker are kept apart from it.
#[test]
fn an_image_path_is_a_word_of_its_own_in_the_message() {
    let mut e = editor("look");
    e.insert_image("/tmp/a.png", None);
    e.handle_paste(&big("y"));
    assert_eq!(submitted(&mut e), format!("look /tmp/a.png {}", big("y")));
}

#[test]
fn replace_range_counts_bytes_over_the_lines_and_stops_at_the_end() {
    let mut e = editor("one\ntwo\nthree");
    e.replace_range(4..7, "2");
    assert_eq!((e.text().as_str(), e.cursor_offset()), ("one\n2\nthree", 5));
    e.replace_range(6..99, "3");
    assert_eq!((e.text().as_str(), e.cursor_offset()), ("one\n2\n3", 7));
}

#[test]
fn a_word_move_right_goes_past_the_spaces_at_the_end_of_a_line() {
    let mut e = editor("ab  ");
    ctrl(&mut e, 'a');
    alt(&mut e, KeyCode::Right);
    assert_eq!(e.cursor_offset(), 2);
    alt(&mut e, KeyCode::Right);
    assert_eq!(e.cursor_offset(), 4);
}

/// A draw at 60 columns: the vertical moves follow the rows of the last one.
fn lay_out(e: &mut Editor) {
    let area = Rect::new(0, 0, 60, 8);
    e.render(area, &mut Buffer::empty(area), &Theme::default());
}

/// Up and Down never leave the cursor inside a paste marker: down goes past it, up goes before it, and its edges are
/// places of their own.
#[test]
fn a_vertical_move_stops_at_the_edge_of_a_paste_marker() {
    let marker = "[paste #1 +30 lines]";
    let ruler = "0123456789012345678901234567";
    let paste = vec!["row"; 30].join("\n");
    // The ruler above the marker: moving down lands at the marker's end, or on its start.
    for (column, landed) in [(5, marker.len()), (0, 0), (marker.len(), marker.len()), (23, 23)] {
        let mut e = Editor::new();
        typed(&mut e, ruler);
        ctrl(&mut e, 'j');
        e.handle_paste(&paste);
        typed(&mut e, " tail");
        lay_out(&mut e);
        press(&mut e, KeyCode::Up);
        press(&mut e, KeyCode::Home);
        for _ in 0..column {
            press(&mut e, KeyCode::Right);
        }
        press(&mut e, KeyCode::Down);
        assert_eq!(e.cursor_offset() - ruler.len() - 1, landed, "down from {column}");
    }
    // The marker above the ruler: moving up lands at the marker's start, or on its end.
    for (column, landed) in [(5, 0), (0, 0), (marker.len(), marker.len()), (23, 23)] {
        let mut e = Editor::new();
        e.handle_paste(&paste);
        typed(&mut e, " tail");
        ctrl(&mut e, 'j');
        typed(&mut e, ruler);
        lay_out(&mut e);
        press(&mut e, KeyCode::Home);
        for _ in 0..column {
            press(&mut e, KeyCode::Right);
        }
        press(&mut e, KeyCode::Up);
        assert_eq!(e.cursor_offset(), landed, "up from {column}");
    }
}

/// A file with a lone CR, a form feed or a Unicode line separator opens, takes keys and comes back byte for byte: the
/// rope under the pane ended a line there and the pane panicked (#93's sweep).
#[test]
fn a_file_with_odd_line_ends_is_edited_and_kept_byte_for_byte() {
    let text = "a\rb\u{b}c\u{c}d\u{85}e\u{2028}f\u{2029}g\r\nsecond\n";
    let mut area = spidair_tui::editor::Area::new();
    area.set_text(text);
    let rect = Rect::new(0, 0, 40, 6);
    let mut buf = Buffer::empty(rect);
    area.render(
        rect,
        &mut buf,
        &spidair_tui::editor::AreaStyle::from_theme(&Theme::default()),
    );
    let shown: String = buf.content().iter().map(ratatui::buffer::Cell::symbol).collect();
    assert!(shown.contains('¶'), "a held line end has a mark: {shown}");
    area.handle_key(KeyEvent::new(KeyCode::End, M::NONE));
    area.handle_key(KeyEvent::new(KeyCode::Char('!'), M::NONE));
    area.render(
        rect,
        &mut buf,
        &spidair_tui::editor::AreaStyle::from_theme(&Theme::default()),
    );
    assert_eq!(area.text(), text.replace("g\r\n", "g!\r\n"));
}

/// An undo after a paste that had scrolled the view left the view past the end of the text: the next draw panicked.
#[test]
fn an_undo_of_a_scrolled_paste_still_draws() {
    let mut area = spidair_tui::editor::Area::new();
    area.set_text("one\n");
    let rect = Rect::new(0, 0, 40, 5);
    let style = spidair_tui::editor::AreaStyle::from_theme(&Theme::default());
    let mut buf = Buffer::empty(rect);
    area.render(rect, &mut buf, &style);
    area.handle_paste(&"line\n".repeat(60));
    area.render(rect, &mut buf, &style);
    assert!(area.scroll_top() > 0, "the view followed the paste");
    assert!(area.undo());
    area.render(rect, &mut buf, &style);
    area.handle_key(KeyEvent::new(KeyCode::Down, M::NONE));
    let shown: String = buf.content().iter().map(ratatui::buffer::Cell::symbol).collect();
    assert!(shown.contains("one"), "{shown}");
}

/// A carriage return is what a terminal sends for a pasted line end.
#[test]
fn every_line_end_of_a_paste_is_one_newline_in_a_file() {
    let mut area = spidair_tui::editor::Area::new();
    area.handle_paste("a\rb\r\nc\u{2028}d");
    assert_eq!(area.text(), "a\nb\nc\nd");
}

#[test]
fn a_span_past_the_text_selects_nothing() {
    let mut area = spidair_tui::editor::Area::new();
    area.set_text("one\ntwo");
    assert!(area.select_span(1, 0, 2), "a span of the second line");
    assert!(!area.select_span(2, 0, 1), "there is no third line");
}
