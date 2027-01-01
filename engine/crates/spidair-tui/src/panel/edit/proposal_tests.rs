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
    view.propose(change, None, a_while_ago());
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
    view.propose(proposal("c", "C"), None, a_while_ago());
    press(&mut view, 'y');
    assert!(!view.review_busy());
    assert_eq!(fs::read_to_string(&file).expect("read"), "a b c\n");
}

#[test]
fn a_y_typed_as_the_proposal_appears_accepts_nothing_and_a_proposal_outlives_the_pane() {
    let dir = tempfile::tempdir().expect("dir");
    let (mut view, file) = proposed(dir.path(), "a\n", proposal("a", "b"));
    view.propose(proposal("a", "b"), None, Instant::now());
    press(&mut view, 'y');
    assert!(!view.review_busy());
    let mut again = EditView::new();
    again.open(file, None);
    assert_eq!(again.proposals(), [proposal("a", "b")]);
}

/// A folder that tries to run things: a `\write18` in the source and a `latexmkrc`, which is Perl code. Neither runs.
/// Needs `pdflatex`; without it the build refuses and there is nothing to see.
#[cfg(unix)]
#[test]
fn a_hostile_folder_runs_nothing_when_it_is_built() {
    let dir = tempfile::tempdir().expect("dir");
    let tex = dir.path().join("report.tex");
    let source = "\\documentclass{article}\\begin{document}\\immediate\\write18{touch escaped}Hi\\end{document}\n";
    fs::write(&tex, source).expect("write");
    for rc in ["latexmkrc", ".latexmkrc"] {
        fs::write(
            dir.path().join(rc),
            "system('touch from_rc');\n$pdflatex = 'touch from_rc';\n",
        )
        .expect("write");
    }
    let built = build_latex(&tex);
    assert!(!dir.path().join("escaped").exists(), "shell escape ran");
    assert!(!dir.path().join("from_rc").exists(), "a latexmkrc ran");
    if on_path("pdflatex").is_some() {
        built.expect("builds");
        assert!(dir.path().join("report.pdf").is_file());
    }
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
    view.propose(proposal("c", "C"), None, a_while_ago());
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
    view.propose(proposal("one", "two"), None, a_while_ago());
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
    view.propose(proposal("a", "b"), None, Instant::now());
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
    view.propose(proposal("b", "B"), None, a_while_ago());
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
fn a_chapter_keeps_its_build_root_after_a_reopen() {
    let dir = tempfile::tempdir().expect("dir");
    let root = dir.path().join("main.tex");
    let chapter = dir.path().join("ch1.tex");
    fs::write(&root, "\\documentclass{article}\\input{ch1}\n").expect("write");
    fs::write(&chapter, "a\n").expect("write");
    let mut view = EditView::new();
    view.open(chapter.clone(), None);
    view.propose(proposal("a", "b"), Some(root.clone()), a_while_ago());
    let mut again = EditView::new();
    again.open(chapter, None);
    assert_eq!(again.review.build_root, Some(root));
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
    view.propose(proposal("a", "b"), None, a_while_ago());
    press(&mut view, 'y');
    wait(&mut view, |v| !v.review_busy());
    assert_eq!(fs::read_to_string(target).expect("read"), "a\n");
}

/// Review of 31 Dec, P1.4: a second `y` during a build started another one on the same `.aux`.
#[test]
fn one_build_of_a_root_runs_at_a_time_and_a_call_during_it_gets_the_next() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (running, built) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (go, held) = std::sync::mpsc::channel::<()>();
    let held = Arc::new(Mutex::new(held));
    let ask = || {
        let (running, built, held) = (running.clone(), built.clone(), held.clone());
        build_in_turn(PathBuf::from("/in/turn/main.tex"), move |_| {
            assert_eq!(running.fetch_add(1, Ordering::SeqCst), 0, "two builds at once");
            held.lock().expect("lock").recv().expect("let on");
            running.fetch_sub(1, Ordering::SeqCst);
            built.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    };
    let first = ask();
    let until = Instant::now() + Duration::from_secs(10);
    while running.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < until, "the build never started");
        std::thread::yield_now();
    }
    let (second, third) = (ask(), ask());
    go.send(()).expect("first");
    go.send(()).expect("second");
    for answer in [first, second, third] {
        answer
            .recv_timeout(Duration::from_secs(10))
            .expect("answered")
            .expect("built");
    }
    assert_eq!(built.load(Ordering::SeqCst), 2);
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
    view.propose(proposal("line 50.\n", "fiftieth\n"), None, a_while_ago());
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
