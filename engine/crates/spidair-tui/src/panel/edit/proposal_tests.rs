use std::fs;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::*;
use crate::theme::Theme;

fn proposal(old: &str, new: &str) -> Proposal {
    Proposal {
        old: old.into(),
        new: new.into(),
    }
}

fn a_while_ago() -> Instant {
    Instant::now()
        .checked_sub(Duration::from_secs(5))
        .expect("the clock is older")
}

fn wait(view: &mut EditView, done: impl Fn(&EditView) -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !done(view) {
        assert!(Instant::now() < until, "nothing happened");
        view.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A pane on a copy of a source with one proposal that has been on screen for a while.
fn proposed(dir: &Path, text: &str, change: Proposal) -> (EditView, PathBuf) {
    let file = dir.join("report.md");
    fs::write(&file, text).expect("write");
    let mut view = EditView::new();
    view.open(file.clone(), None);
    wait(&mut view, EditView::is_loaded);
    view.propose(change, a_while_ago());
    screen(&mut view);
    (view, file)
}

fn press(view: &mut EditView, c: char) {
    view.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), Instant::now());
}

#[test]
fn nothing_is_written_until_y_and_y_writes_the_new_text() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, file) = proposed(dir.path(), "one\r\ntwo\r\nthree\r\n", proposal("two\n", "deux\n"));
    let area = Rect::new(0, 0, 80, 20);
    let mut buf = Buffer::empty(area);
    view.render(area, &mut buf, &Theme::default(), Instant::now());
    let screen: String = buf.content().iter().map(ratatui::buffer::Cell::symbol).collect();
    for part in ["-two", "+deux", "agent proposes (1 of 1)", "y accept"] {
        assert!(screen.contains(part), "{part} in {screen}");
    }
    assert_eq!(fs::read_to_string(&file).expect("read"), "one\r\ntwo\r\nthree\r\n");
    assert!(sidecar(&file).is_file(), "kept beside the file");
    press(&mut view, 'y');
    wait(&mut view, |v| v.proposals().is_empty());
    assert_eq!(fs::read_to_string(&file).expect("read"), "one\r\ndeux\r\nthree\r\n");
    assert!(!sidecar(&file).exists());
    assert!(view.review.decisions[0].starts_with("accepted in report.md"));
}

#[test]
fn a_file_that_lost_the_text_is_not_touched_and_n_drops_the_proposal() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, file) = proposed(dir.path(), "old words\n", proposal("old words", "new words"));
    fs::write(&file, "his own words\n").expect("write");
    press(&mut view, 'y');
    wait(&mut view, |v| !v.review_busy());
    assert_eq!(fs::read_to_string(&file).expect("read"), "his own words\n");
    assert_eq!(view.proposals().len(), 1);
    press(&mut view, 'n');
    assert_eq!(view.proposals(), []);
    assert_eq!(fs::read_to_string(&file).expect("read"), "his own words\n");
}

#[test]
fn unsaved_typing_wins_over_y_and_e_leaves_the_file_alone() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, file) = proposed(dir.path(), "a b c\n", proposal("b", "B"));
    press(&mut view, 'e');
    assert!(view.dirty(), "the new text is in the buffer");
    assert_eq!(view.text(), "a B c\n");
    assert_eq!(fs::read_to_string(&file).expect("read"), "a b c\n");
    view.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), Instant::now());
    view.propose(proposal("c", "C"), a_while_ago());
    press(&mut view, 'y');
    assert!(!view.review_busy());
    assert_eq!(fs::read_to_string(&file).expect("read"), "a b c\n");
}

#[test]
fn a_y_typed_as_the_proposal_appears_accepts_nothing_and_a_proposal_outlives_the_pane() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, file) = proposed(dir.path(), "a\n", proposal("a", "b"));
    view.propose(proposal("a", "b"), Instant::now());
    press(&mut view, 'y');
    assert!(!view.review_busy());
    let mut again = EditView::new();
    again.open(file, None);
    assert_eq!(again.proposals(), [proposal("a", "b")]);
}

/// A folder may hold a link under the proposals' name: nothing is written through it.
#[cfg(unix)]
#[test]
fn a_link_where_the_proposals_are_kept_is_not_written_through() {
    let dir = tempfile::tempdir().expect("dir");
    let victim = dir.path().join("victim");
    fs::write(&victim, "keep me").expect("write");
    std::os::unix::fs::symlink(&victim, dir.path().join("report.md.proposals.json")).expect("link");
    proposed(dir.path(), "a\n", proposal("a", "b"));
    assert_eq!(fs::read_to_string(victim).expect("read"), "keep me");
}

fn screen(view: &mut EditView) -> String {
    let area = Rect::new(0, 0, 80, 20);
    let mut buf = Buffer::empty(area);
    view.render(area, &mut buf, &Theme::default(), Instant::now());
    buf.content().iter().map(ratatui::buffer::Cell::symbol).collect()
}

/// Review of 31 Dec, P0.1: the newest of two proposals on one line was hidden, and `y` wrote it.
#[test]
fn y_writes_the_proposal_that_is_drawn_when_two_stand_on_one_line() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, file) = proposed(dir.path(), "a b c\n", proposal("a", "A"));
    view.blur();
    view.propose(proposal("c", "C"), a_while_ago());
    let shown = screen(&mut view);
    assert!(shown.contains("+a b C") && !shown.contains("+A b c"), "{shown}");
    press(&mut view, 'y');
    wait(&mut view, |v| !v.review_busy());
    assert_eq!(fs::read_to_string(file).expect("read"), "a b C\n");
}

/// Review of 31 Dec, P0.2: a proposal arriving while he typed made his next letters answers.
#[test]
fn a_proposal_arriving_while_he_types_leaves_him_typing() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("report.md");
    fs::write(&file, "one\n").expect("write");
    let mut view = EditView::new();
    view.open(file.clone(), None);
    wait(&mut view, EditView::is_loaded);
    press(&mut view, 'i');
    view.propose(proposal("one", "two"), a_while_ago());
    press(&mut view, 'y');
    press(&mut view, 'n');
    assert!(view.text().contains("yn"), "his letters are text: {:?}", view.text());
    assert_eq!(view.proposals().len(), 1);
    assert_eq!(fs::read_to_string(file).expect("read"), "one\n");
}

#[test]
fn n_and_e_typed_as_the_proposal_appears_do_nothing() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, _file) = proposed(dir.path(), "a\n", proposal("a", "b"));
    view.propose(proposal("a", "b"), Instant::now());
    press(&mut view, 'n');
    press(&mut view, 'e');
    assert_eq!(view.proposals().len(), 1);
    assert!(!view.dirty());
}

/// Review of 31 Dec, P1.5: `]` before the write answered recorded the other proposal as accepted.
#[test]
fn the_proposal_that_was_accepted_is_the_one_removed() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, _file) = proposed(dir.path(), "a\n\nb\n", proposal("a", "A"));
    view.blur();
    view.propose(proposal("b", "B"), a_while_ago());
    screen(&mut view);
    press(&mut view, 'y');
    press(&mut view, '[');
    wait(&mut view, |v| !v.review_busy());
    assert_eq!(view.proposals(), [proposal("a", "A")]);
}

/// Review of 31 Dec, P1.5: the file read again while the write ran dropped its answer.
#[test]
fn an_accept_survives_the_file_being_opened_again() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, file) = proposed(dir.path(), "a\n", proposal("a", "b"));
    press(&mut view, 'y');
    view.open(file, None);
    wait(&mut view, |v| !v.review.decisions.is_empty());
    assert_eq!(view.proposals(), []);
}

#[test]
fn characters_that_cannot_be_seen_are_drawn_as_a_dot() {
    for c in ['\u{200b}', '\u{200e}', '\u{200f}', '\u{61c}', '\u{feff}', '\u{e0041}'] {
        assert_eq!(drawn(c), '·', "U+{:04X}", u32::from(c));
    }
}

/// Review of 31 Dec: `notes.md -> ~/.bashrc` passed the extension check and `y` wrote the target.
#[cfg(unix)]
#[test]
fn y_does_not_write_through_a_link() {
    let dir = tempfile::tempdir().expect("dir");
    let target = dir.path().join("profile");
    fs::write(&target, "a\n").expect("write");
    let link = dir.path().join("notes.md");
    std::os::unix::fs::symlink(&target, &link).expect("link");
    let mut view = EditView::new();
    view.open(link, None);
    wait(&mut view, EditView::is_loaded);
    view.propose(proposal("a", "b"), a_while_ago());
    press(&mut view, 'y');
    wait(&mut view, |v| !v.review_busy());
    assert_eq!(fs::read_to_string(target).expect("read"), "a\n");
}

#[test]
fn a_root_takes_in_what_it_includes_and_nothing_it_only_stands_beside() {
    let dir = tempfile::tempdir().expect("dir");
    let at = |name: &str| dir.path().join(name);
    fs::create_dir(at("parts")).expect("dir");
    fs::write(
        at("main.tex"),
        "\\input{parts/one} % \\input{old}\n50\\% \\include{parts/two.tex}\n",
    )
    .expect("write");
    fs::write(at("parts/one.tex"), "\\subfile{parts/deep}\n").expect("write");
    for name in ["parts/two.tex", "parts/deep.tex", "old.tex"] {
        fs::write(at(name), "x\n").expect("write");
    }
    for name in ["main.tex", "parts/one.tex", "parts/two.tex", "parts/deep.tex"] {
        assert!(includes(&at("main.tex"), &at(name)), "{name}");
    }
    assert!(!includes(&at("main.tex"), &at("old.tex")), "commented out");
    assert!(!includes(&at("parts/two.tex"), &at("parts/one.tex")));
}

/// `p` asks for the page of the line on show, in a LaTeX source only.
#[test]
fn p_asks_for_the_page_of_the_line_on_show_in_a_latex_source() {
    let dir = tempfile::tempdir().expect("dir");
    for (name, asked) in [("a.tex", true), ("a.md", false)] {
        let file = dir.path().join(name);
        fs::write(&file, "one\ntwo\nthree\n").expect("write");
        let mut view = EditView::new();
        view.open(file.clone(), Some(2));
        wait(&mut view, EditView::is_loaded);
        assert_eq!(screen(&mut view).contains("p page"), asked);
        press(&mut view, 'p');
        assert_eq!(view.take_page_wanted(), asked.then(|| (file.clone(), 2)));
    }
}

/// A click on the page moves a source that shows a proposal to the clicked line; the first `y` after comes back.
#[test]
fn a_line_gone_to_from_the_page_is_shown_and_y_answers_only_what_is_on_screen_again() {
    let dir = tempfile::tempdir().expect("dir");
    let text = (1..=60).map(|n| format!("line {n}\n")).collect::<Vec<_>>().concat();
    let (mut view, file) = proposed(dir.path(), &text, proposal("line 2\n", "second\n"));
    view.show_line(50);
    let shown = screen(&mut view);
    assert!(shown.contains("line 50") && !shown.contains("+second"), "{shown}");
    press(&mut view, 'y');
    assert!(!view.review_busy());
    assert!(screen(&mut view).contains("+second"));
    assert_eq!(fs::read_to_string(file).expect("read"), text);
}

/// Second review of 1 Jan, A: scrolled from the first proposal to the second, `y` wrote the first, off screen.
#[test]
fn y_scrolled_away_from_the_current_proposal_comes_back_to_it_before_it_writes() {
    let dir = tempfile::tempdir().expect("dir");
    let text = (1..=60).map(|n| format!("line {n}.\n")).collect::<Vec<_>>().concat();
    let (mut view, file) = proposed(dir.path(), &text, proposal("line 2.\n", "second\n"));
    view.propose(proposal("line 50.\n", "fiftieth\n"), a_while_ago());
    screen(&mut view);
    for _ in 0..45 {
        press(&mut view, 'j');
    }
    let shown = screen(&mut view);
    assert!(shown.contains("+fiftieth") && !shown.contains("+second"), "{shown}");
    assert!(
        !shown.contains("(2 of 2) · y accept"),
        "the keys stand on the current one only: {shown}"
    );
    press(&mut view, 'y');
    assert!(!view.review_busy());
    let back = screen(&mut view);
    assert!(
        back.contains("+second") && back.contains("(1 of 2) · y accept"),
        "{back}"
    );
    assert_eq!(fs::read_to_string(&file).expect("read"), text);
    press(&mut view, 'y');
    wait(&mut view, |v| !v.review_busy());
    assert!(fs::read_to_string(file).expect("read").contains("second\n"));
}

#[test]
fn a_chapter_finds_the_main_file_that_includes_it() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let write = |name: &str, text: &str| {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
        std::fs::write(&path, text).expect("write");
        path
    };
    let chapter = write("chapters/intro.tex", "Text.\n");
    let orphan = write("chapters/orphan.tex", "Text.\n");
    let main = write(
        "main.tex",
        "\\input{preamble}\n\\begin{document}\n\\include{chapters/intro}\n% \\input{chapters/orphan}\n",
    );
    let planning = write(
        "a-planning.tex",
        "\\documentclass{article}\n\\input{chapters/intro.tex}\n",
    );
    write("preamble.tex", "\\documentclass{report}\n");
    write("other.tex", "\\documentclass{article}\n");
    assert_eq!(tex_root(&chapter), Some(main.clone()), "main.tex before another name");
    assert_eq!(tex_root(&orphan), None, "a commented include is none");
    assert_eq!(tex_root(&main), Some(main.clone()));
    write("a-planning.pdf", "%PDF");
    assert_eq!(tex_root(&chapter), Some(planning), "a built one before one that is not");
}

#[test]
fn an_include_that_goes_round_ends_and_a_file_too_big_is_not_read() {
    let dir = tempfile::tempdir().expect("dir");
    let at = |name: &str| dir.path().join(name);
    fs::write(at("a.tex"), "\\input{b}\n").expect("write");
    fs::write(at("b.tex"), "\\input{a}\n").expect("write");
    assert!(!includes(&at("a.tex"), &at("c.tex")));

    let limit = 4 * 1024 * 1024;
    for (size, read) in [(limit - 1, true), (limit, false)] {
        let mut text = "\\input{c}\n".to_owned();
        text.push_str(&"%".repeat(size - text.len()));
        fs::write(at("a.tex"), text).expect("write");
        assert_eq!(includes(&at("a.tex"), &at("c.tex")), read, "{size} bytes");
    }
}

#[test]
fn a_line_is_cut_into_rows_by_its_width_and_shows_what_cannot_be_seen() {
    assert_eq!(occurrences("a a a", "a"), (3, Some(0)));
    assert_eq!(wrapped("abcdefg", 3), ["abc", "def", "g"]);
    // A character wider than the row stands in a row of its own.
    assert_eq!(wrapped("世a", 1), ["世", "a"]);
    assert_eq!(wrapped("a\u{1b}b\tc\r", 9), ["a·b c"]);
}

#[test]
fn the_lines_of_a_proposal_are_whole_lines() {
    let text = "ab\ncd ef\ngh\n";
    assert_eq!(lines_of(text, &proposal("ef", "x")), Some((3, 9)));
    assert_eq!(lines_of(text, &proposal("cd ef\n", "x")), Some((3, 9)));
    assert_eq!(lines_of(text, &proposal("gh", "x")), Some((9, 12)));
}

#[test]
fn of_two_proposals_whose_text_is_gone_only_the_current_one_takes_n() {
    let list = [proposal("gone", "x"), proposal("lost", "y")];
    let (rows, focus) = review_rows("a\n", &list, 1, 200);
    let said: Vec<&str> = rows.iter().map(|row| row.text.as_str()).collect();
    let dropped: Vec<usize> = (0..said.len()).filter(|&i| said[i].contains("n drops it")).collect();
    assert_eq!(dropped, [focus.start]);
    assert_eq!(said[focus.end - 1].trim(), "y");
}

#[test]
fn a_line_asked_for_does_not_take_the_keys_from_typing() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, file) = proposed(dir.path(), "a\nb\n", proposal("a", "c"));
    view.set_mode(Mode::Diff);
    view.show_line(2);
    assert_eq!(view.mode, Mode::File);
    view.begin_edit();
    view.show_line(1);
    assert!(view.editing());
    view.propose(proposal("b", "d"), a_while_ago());
    assert!(view.editing() && view.review.queued);
    assert_eq!(fs::read_to_string(file).expect("read"), "a\nb\n");
}

#[test]
fn p_without_a_change_on_show_asks_for_the_cursor_or_for_what_was_scrolled_to() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("a.tex");
    fs::write(
        &file,
        (1..=90).map(|n| format!("line {n}\n")).collect::<Vec<_>>().concat(),
    )
    .expect("write");
    let mut view = EditView::new();
    view.open(file, None);
    wait(&mut view, EditView::is_loaded);
    screen(&mut view);
    let page = view.page;
    let asked = |view: &mut EditView, cursor: usize, top: usize| {
        let area = view.area.as_mut().expect("loaded");
        area.goto_line(cursor);
        let from = i32::try_from(area.scroll_top()).expect("rows");
        area.scroll_by(i32::try_from(top).expect("rows") - from);
        assert_eq!((area.cursor_line(), area.scroll_top()), (cursor, top));
        press(view, 'p');
        view.take_page_wanted().expect("asked").1 as usize
    };
    // In the window: the cursor's line, from 1.
    assert_eq!(asked(&mut view, 40, 40), 41);
    assert_eq!(asked(&mut view, 40, 41 - page), 41);
    // Above it or just below it: a line a third down the window.
    assert_eq!(asked(&mut view, 40, 50), 50 + page / 3 + 1);
    assert_eq!(asked(&mut view, 40, 40 - page), 40 - page + page / 3 + 1);
}

#[test]
fn p_asks_for_the_line_of_the_change_under_review_or_of_the_line_gone_to() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("a.tex");
    let text = (1..=60).map(|n| format!("line {n}.\n")).collect::<Vec<_>>().concat();
    fs::write(&file, text).expect("write");
    let mut view = EditView::new();
    view.open(file, None);
    wait(&mut view, EditView::is_loaded);
    view.propose(proposal("line 30.\n", "thirtieth\n"), a_while_ago());
    screen(&mut view);
    press(&mut view, 'p');
    assert_eq!(view.take_page_wanted().map(|(_, line)| line), Some(30));
    view.show_line(50);
    press(&mut view, 'p');
    assert_eq!(view.take_page_wanted().map(|(_, line)| line), Some(50));
}

/// The number of the first numbered line on screen.
fn top_line(view: &mut EditView) -> usize {
    let area = Rect::new(0, 0, 80, 20);
    let mut buf = Buffer::empty(area);
    view.render(area, &mut buf, &Theme::default(), Instant::now());
    (0..20)
        .find_map(|y| {
            let row: String = (0..80).map(|x| buf[(x, y)].symbol()).collect();
            row.split_once(" line ")?.0.trim().parse().ok()
        })
        .expect("a numbered line")
}

fn hundred_lines() -> String {
    (1..=100).map(|n| format!("line {n}.\n")).collect::<Vec<_>>().concat()
}

#[test]
fn the_keys_scroll_the_review_by_a_row_or_a_window() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, _) = proposed(dir.path(), &hundred_lines(), proposal("line 50.\n", "fiftieth\n"));
    let start = top_line(&mut view);
    let page = view.page;
    // A quarter of the window stands above the change.
    assert_eq!(start, 50 - page / 4);
    let mut after = |code| {
        view.on_key(KeyEvent::new(code, KeyModifiers::NONE), Instant::now());
        top_line(&mut view)
    };
    assert_eq!(after(KeyCode::Char('j')), start + 1);
    assert_eq!(after(KeyCode::Down), start + 2);
    assert_eq!(after(KeyCode::Char('k')), start + 1);
    assert_eq!(after(KeyCode::Up), start);
    assert_eq!(after(KeyCode::PageUp), start - page);
    assert_eq!(after(KeyCode::PageDown), start);
}

#[test]
fn a_line_gone_to_stands_a_quarter_down_the_window() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, _) = proposed(dir.path(), &hundred_lines(), proposal("line 2.\n", "second\n"));
    view.show_line(70);
    let top = top_line(&mut view);
    assert_eq!(top, 70 - view.page / 4);
}

#[test]
fn the_brackets_go_round_the_proposals_both_ways() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, _) = proposed(dir.path(), "a\nb\nc\n", proposal("a", "A"));
    view.propose(proposal("b", "B"), a_while_ago());
    view.propose(proposal("c", "C"), a_while_ago());
    view.review.current = 0;
    for (key, at) in [(']', 1), (']', 2), (']', 0), ('[', 2), ('[', 1), ('[', 0)] {
        press(&mut view, key);
        assert!(
            screen(&mut view).contains(&format!("({} of 3) · y accept", at + 1)),
            "{key} to {at}"
        );
    }
}

#[test]
fn y_answers_from_half_a_second_after_a_proposal_and_never_with_ctrl_or_alt() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, _) = proposed(dir.path(), "a\n", proposal("a", "b"));
    let y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
    let arrived = view.review.arrived.expect("arrived");
    for held in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
        let key = KeyEvent::new(KeyCode::Char('y'), held);
        assert_eq!(view.review_key(key, arrived + TOO_SOON), None);
    }
    assert_eq!(view.review_key(y, arrived + Duration::from_millis(100)), Some(true));
    assert!(!view.review_busy(), "too soon");
    view.review_key(y, arrived + TOO_SOON);
    assert!(view.review_busy(), "half a second is enough");
}

#[test]
fn y_writes_nothing_over_unsaved_text_or_while_a_save_runs() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, _) = proposed(dir.path(), "a\n", proposal("a", "b"));
    for (dirty, saving) in [(true, false), (false, true)] {
        (view.dirty, view.saving) = (dirty, saving);
        press(&mut view, 'y');
        assert!(!view.review_busy());
        assert!(said(&view).contains("unsaved text"));
    }
}

/// `y` on one proposal, then `]` before the write answers: the one gone to stays on show.
#[test]
fn an_accept_that_answers_late_leaves_the_proposal_on_show_in_front() {
    for (moves, then) in [(1, "(1 of 2)"), (2, "(2 of 2)")] {
        let dir = tempfile::tempdir().expect("dir");
        let (mut view, _) = proposed(dir.path(), "a\nb\nc\n", proposal("a", "A"));
        view.propose(proposal("b", "B"), a_while_ago());
        view.propose(proposal("c", "C"), a_while_ago());
        view.review.current = 0;
        screen(&mut view);
        press(&mut view, 'y');
        for _ in 0..moves {
            press(&mut view, ']');
        }
        wait(&mut view, |v| !v.review_busy());
        wait(&mut view, EditView::is_loaded);
        assert!(screen(&mut view).contains(&format!("{then} · y accept")), "{moves}");
    }
}

#[test]
fn an_accept_that_answers_after_another_file_was_opened_drops_only_its_own() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, file) = proposed(dir.path(), "a\nb\n", proposal("a", "A"));
    view.propose(proposal("b", "B"), a_while_ago());
    view.review.current = 0;
    screen(&mut view);
    press(&mut view, 'y');
    let other = dir.path().join("other.md");
    fs::write(&other, "x\n").expect("write");
    view.open(other, None);
    wait(&mut view, |v| !v.review_busy());
    assert_eq!(kept(&file).expect("kept").proposals, [proposal("b", "B")]);
}

#[test]
fn reading_the_same_file_again_keeps_the_place_and_what_was_decided() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, file) = proposed(dir.path(), "a\nb\nc\n", proposal("a", "A"));
    view.propose(proposal("b", "B"), a_while_ago());
    view.propose(proposal("c", "C"), a_while_ago());
    screen(&mut view);
    press(&mut view, 'n');
    view.review.current = 1;
    view.load_proposals();
    assert_eq!(view.review.current, 1);
    assert!(view.review.arrived.is_some());
    assert_eq!(view.review.decisions.len(), 1);
    view.load_proposals();
    assert_eq!(view.review.current, 1);
    // Another file starts at its own first proposal.
    let other = dir.path().join("other.md");
    fs::write(&other, "x\ny\n").expect("write");
    keep(&other, &[proposal("x", "X"), proposal("y", "Y")]).expect("kept");
    view.path = Some(other);
    view.load_proposals();
    assert_eq!((view.review.current, view.review.arrived), (0, None));
    view.path = Some(file);
}

/// A change of `len` new lines: `len + 2` rows with the old line and the keys.
fn long_change(len: usize) -> Proposal {
    proposal("line 50.\n", &"new\n".repeat(len))
}

#[test]
fn y_needs_all_of_a_change_on_screen_and_of_a_taller_one_its_end() {
    let dir = tempfile::tempdir().expect("dir");
    let (view, _) = proposed(dir.path(), &hundred_lines(), proposal("line 50.\n", "x\n"));
    let page = view.page;
    // It fills the window: all of it is there, and `y` writes.
    for (len, presses) in [(page - 2, 1), (page - 3, 1), (page + 8, 2)] {
        let dir = tempfile::tempdir().expect("dir");
        let (mut view, _) = proposed(dir.path(), &hundred_lines(), long_change(len));
        for press_at in 1..=presses {
            let shown = screen(&mut view);
            press(&mut view, 'y');
            assert_eq!(
                view.review_busy(),
                press_at == presses,
                "{len} rows, press {press_at}: {shown}"
            );
        }
        assert!(screen(&mut view).contains("y accept"), "{len}");
    }
}

#[test]
fn a_click_on_a_proposal_takes_the_keys_only_and_a_modified_y_copies_nothing() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, _) = proposed(dir.path(), "a\nb\n", proposal("a", "c"));
    for held in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
        view.on_key(KeyEvent::new(KeyCode::Char('y'), held), Instant::now());
        assert_eq!(view.take_copy(), None, "{held:?}");
    }
    let click = |view: &mut EditView| {
        let ev = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        view.on_mouse(ev, Rect::new(0, 0, 80, 20), crate::panel::wheel::Wheel::default())
    };
    view.blur();
    assert!(click(&mut view));
    assert!(!view.editing(), "`y` is next, not text");
    view.review.list.clear();
    assert!(click(&mut view));
    assert!(view.editing());
}

/// Past the home folder only a file that lies there is looked for; in the home folder itself its own folder still is.
#[test]
fn a_main_file_is_not_looked_for_in_or_above_the_home_folder() {
    let dir = tempfile::tempdir().expect("dir");
    let at = |name: &str| dir.path().join(name);
    fs::create_dir_all(at("home/work/deep")).expect("dirs");
    let chapter = at("home/work/deep/ch.tex");
    fs::write(&chapter, "Text.\n").expect("write");
    let main = |name: &str, include: &str| {
        let text = format!("\\documentclass{{article}}\n\\input{{{include}}}\n");
        fs::write(at(name), text).expect("write");
        at(name)
    };
    let home = at("home");
    let elsewhere = tempfile::tempdir().expect("dir");
    let other = Some(elsewhere.path());
    let above = main("above.tex", "home/work/deep/ch");
    assert_eq!(tex_root_for(&chapter, Some(&home)), None);
    assert_eq!(tex_root_for(&chapter, other), Some(above));
    let in_home = main("home/in.tex", "work/deep/ch");
    assert_eq!(tex_root_for(&chapter, Some(&home)), None, "the home folder itself");
    let own = at("home/loose.tex");
    fs::write(&own, "Text.\n").expect("write");
    let beside = main("home/beside.tex", "loose");
    assert_eq!(tex_root_for(&own, Some(&home)), Some(beside));
    assert_eq!(tex_root_for(&chapter, other), Some(in_home));
}

#[test]
fn a_class_file_or_a_built_one_that_nothing_includes_is_its_own() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("a.tex");
    for (text, pdf, own) in [
        ("\\documentclass{x}\n", false, true),
        ("x\n", false, false),
        ("x\n", true, true),
    ] {
        fs::write(&file, text).expect("write");
        if pdf {
            fs::write(file.with_extension("pdf"), "%PDF").expect("write");
        }
        assert_eq!(tex_root_for(&file, None), own.then(|| file.clone()), "{text}{pdf}");
    }
}

/// Two hundred files of a document are followed; the chain ends there.
#[test]
fn a_document_is_followed_through_two_hundred_files() {
    let dir = tempfile::tempdir().expect("dir");
    let at = |i: usize| dir.path().join(format!("f{i}.tex"));
    for i in 0..202 {
        fs::write(at(i), format!("\\input{{f{}}}\n", i + 1)).expect("write");
    }
    assert!(includes(&at(0), &at(200)));
    assert!(!includes(&at(0), &at(201)));
}

fn said(view: &EditView) -> &str {
    view.notice.as_ref().map_or("", |(text, _)| text)
}
