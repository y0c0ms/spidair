use std::fs;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use spidair_pdf::wire::{PageSize, Reply};
use spidair_tui::panel::edit::Proposal;
use spidair_tui::panel::side::SideView;
use spidair_tui::panel::side::document::{Change, DocCall, DocRequest};

use super::*;
use crate::docx;
use crate::word::stamp_of;

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn change(old: &str, new: &str) -> Proposal {
    Proposal {
        old: old.into(),
        new: new.into(),
    }
}

/// A view on a copy of the report with two proposals, as if drawn a second ago (no `LibreOffice` runs for the test).
fn view(dir: &Path) -> PdfView {
    let file = dir.join("report.docx");
    fs::write(&file, docx::tests::REPORT).expect("written");
    let mut word = Box::new(Word::new(&file, &dir.join("store")));
    word.proposals = vec![change("sixteen", "thirty-two"), change("closes the", "ends the")];
    word.on_screen = Some(word.proposals[0].clone());
    word.since = Instant::now().checked_sub(Duration::from_secs(1));
    let mut view = PdfView::new();
    view.word = Some(word);
    show(&mut view);
    view
}

/// As after a draw with the current change on the one page on show, a second ago.
fn show(view: &mut PdfView) {
    let word = view.word.as_mut().expect("word");
    word.place = word.proposals[word.current].old.clone();
    word.seen = Instant::now().checked_sub(Duration::from_secs(1));
    view.pages = vec![PageSize { w: 600.0, h: 800.0 }];
    view.lines.insert(0, vec![word.place.clone()]);
    view.boxes.insert(0, vec![[10.0, 100.0, 200.0, 120.0]]);
    view.shown_pages = vec![0];
    view.drawn_spans = vec![(0, 0.0, 1.0)];
}

fn untouched(dir: &Path) -> bool {
    fs::read(dir.join("report.docx")).expect("read") == docx::tests::REPORT
}

#[test]
fn y_writes_only_the_proposal_that_is_on_screen_and_has_been_there_a_moment() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut view = view(dir.path());
    let word = view.word.as_mut().expect("word");
    word.since = Some(Instant::now());
    view.on_key(key('y'));
    view.on_key(key('n'));
    assert!(untouched(dir.path()) && view.decided.is_empty(), "too soon");
    let word = view.word.as_mut().expect("word");
    word.since = Instant::now().checked_sub(Duration::from_secs(1));
    word.on_screen = None;
    view.on_key(key('y'));
    assert!(untouched(dir.path()) && view.decided.is_empty(), "not drawn");
    view.word.as_mut().expect("word").on_screen = Some(change("sixteen", "thirty-two"));
    view.on_key(key('y'));
    assert_eq!(view.decided, ["accepted in report.docx: \"thirty-two\""]);
    let written = fs::read(dir.path().join("report.docx")).expect("read");
    let text = docx::text(&written).expect("reads").join("\n");
    assert!(text.contains("thirty-two") && text.contains("closes the"), "{text}");
}

#[test]
fn n_drops_it_and_the_file_is_not_touched_and_in_another_mode_the_keys_are_the_views() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut view = view(dir.path());
    view.mode = Mode::Highlight;
    assert!(!view.word_key(key('n'), Instant::now()));
    view.mode = Mode::Scroll;
    view.on_key(key('n'));
    assert_eq!(view.decided, ["refused in report.docx: \"thirty-two\""]);
    assert_eq!(view.word.as_ref().expect("word").proposals.len(), 1);
    assert!(untouched(dir.path()));
    let kept = fs::read_to_string(dir.path().join("report.docx.proposals.json")).expect("kept");
    assert!(kept.contains("ends the") && !kept.contains("sixteen"), "{kept}");
}

#[test]
fn a_new_proposal_queues_and_the_current_one_does_not_change() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut view = view(dir.path());
    let said = view.propose_word(change("measured, up", "tested, up"));
    assert!(said.contains("(3 open)"), "{said}");
    let word = view.word.as_ref().expect("word");
    assert_eq!((word.current, word.on_screen.is_some()), (0, true));
    assert!(view.propose_word(change("nowhere", "x")).starts_with("not proposed"));
    assert!(untouched(dir.path()));
}

#[test]
fn the_answer_to_opening_gives_the_paragraphs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let view = view(dir.path());
    let text = view.word_text().expect("text");
    assert!(
        text.contains("The energy per request falls with batching on the card"),
        "{text}"
    );
}

#[test]
fn a_call_that_proposes_for_a_word_file_opens_it_and_is_answered_at_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("report.docx");
    fs::write(&file, docx::tests::REPORT).expect("written");
    let mut view = PdfView::new();
    let (reply, mut answer) = tokio::sync::oneshot::channel();
    let request = DocRequest {
        open: Some(file.clone()),
        propose: Some(Change {
            file: file.clone(),
            proposal: change("sixteen", "thirty-two"),
            line: 0,
            whole: false,
        }),
        ..DocRequest::default()
    };
    view.take_call(DocCall::new(request, reply));
    let said = answer.try_recv().expect("answered");
    assert!(said.starts_with("proposed in report.docx"), "{said}");
    assert_eq!(view.open_document(), Some(file.as_path()));
    assert!(fs::read(&file).expect("read") == docx::tests::REPORT);
}

/// Second review of 1 Jan, B: a change that was never found on the page was written.
#[test]
fn y_writes_nothing_until_the_lines_of_the_change_are_on_show() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut view = view(dir.path());
    // Just after a redraw: no page lines yet.
    view.lines.clear();
    view.on_key(key('y'));
    assert!(untouched(dir.path()) && view.decided.is_empty(), "no lines");
    // Lines of the page, none with the change.
    view.lines.insert(0, vec!["something else".into()]);
    view.on_key(key('y'));
    assert!(untouched(dir.path()), "not found");
    // The change lies below the part of the page on show.
    show(&mut view);
    view.drawn_spans = vec![(0, 0.5, 1.0)];
    view.on_key(key('y'));
    assert!(untouched(dir.path()), "off screen");
    // On show for the first time: not at once.
    show(&mut view);
    view.word.as_mut().expect("word").seen = None;
    view.on_key(key('y'));
    view.note_change_drawn(Instant::now());
    view.on_key(key('y'));
    assert!(untouched(dir.path()) && view.decided.is_empty(), "just drawn");
    show(&mut view);
    view.on_key(key('y'));
    assert!(!untouched(dir.path()));
}

#[test]
fn a_copy_is_not_made_while_proposals_are_drawn_in_the_pages() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut view = view(dir.path());
    view.path = Some(dir.path().join("drawn.pdf"));
    view.export();
    assert!(
        view.notice.as_deref().is_some_and(|n| n.starts_with("no copy")),
        "{:?}",
        view.notice
    );
    assert!(view.copying.is_none() && !dir.path().join("report.annotated.pdf").exists());
}

fn wait_for_drawing(view: &mut PdfView) {
    let until = Instant::now() + Duration::from_secs(150);
    while !view.drain_word() {
        assert!(Instant::now() < until, "never drawn");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn drawn_copies_lie_in_the_agent_dir() {
    let home = Path::new("/home/me");
    let usual = home.join(".config/spidair/agent/documents");
    assert_eq!(store_in(None, home), usual);
    assert_eq!(store_in(Some("".into()), home), usual);
    assert_eq!(store_in(Some("/a".into()), home), Path::new("/a/documents"));
    assert!(store().ends_with("documents"));
}

/// A file named again is not read anew; one with kept proposals is gone to once it is drawn.
#[test]
fn a_word_file_is_opened_once_and_its_drawing_is_taken() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("report.docx");
    fs::write(&file, docx::tests::REPORT).expect("written");
    let mut view = PdfView::new();
    assert!(!view.drain_word());
    view.open_word(&file);
    assert!(view.word.as_ref().is_some_and(|word| !word.go && word.drawing()));
    let seen = view.generation;
    assert_eq!(seen, 1, "replies for the file before are dropped");
    view.open_word(&file);
    assert_eq!(view.generation, seen);
    wait_for_drawing(&mut view);

    let mut word = Word::new(&file, &dir.path().join("store"));
    word.proposals = vec![change("sixteen", "thirty-two")];
    word.keep().expect("kept");
    let other = dir.path().join("other.docx");
    fs::write(&other, docx::tests::REPORT).expect("written");
    view.open_word(&other);
    assert_ne!(view.generation, seen);
    view.open_word(&file);
    assert!(view.word.as_ref().is_some_and(|word| word.go));
    let hint = view.word_hint().expect("a proposal");
    assert!(
        hint.starts_with("proposed 1/1") && hint.ends_with("thirty-two"),
        "{hint}"
    );
}

#[test]
fn the_view_goes_to_the_words_of_a_change() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut view = view(dir.path());
    view.pages = vec![PageSize { w: 600.0, h: 800.0 }; 2];
    view.lines.insert(1, vec!["the words".into()]);
    view.boxes.insert(1, vec![[10.0, 300.0, 200.0, 320.0]]);
    view.go_to_words("the words".into());
    assert_eq!(view.goto, Some(1));
}

#[test]
fn a_chord_answers_nothing_and_the_brackets_go_round() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut view = view(dir.path());
    for held in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
        assert!(!view.word_key(KeyEvent::new(KeyCode::Char('n'), held), Instant::now()));
    }
    assert_eq!(view.decided, Vec::<String>::new());
    let word = view.word.as_mut().expect("word");
    word.proposals.push(change("footed", "x"));
    for (c, at) in [(']', 1), (']', 2), (']', 0), ('[', 2), ('[', 1)] {
        assert!(view.word_key(key(c), Instant::now()));
        assert_eq!(view.word.as_ref().expect("word").current, at, "{c}");
    }
}

#[test]
fn a_line_counts_as_shown_when_its_whole_height_is() {
    let dir = tempfile::tempdir().expect("tempdir");
    let view = view(dir.path());
    // The line stands from 100 to 120 of 800 points; a hundredth of the page is allowed above and below.
    for (top, bottom, whole) in [(0.13, 0.145, true), (0.14, 0.145, false), (0.13, 0.135, false)] {
        assert_eq!(view.lines_within(0, "sixteen", top, bottom), whole, "{top} {bottom}");
    }
    assert!(!view.lines_within(1, "sixteen", 0.0, 1.0));
    assert!(!view.lines_within(0, "not there", 0.0, 1.0));
}

#[test]
fn the_time_before_y_starts_when_the_change_is_drawn() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut view = view(dir.path());
    view.word.as_mut().expect("word").seen = None;
    view.note_change_drawn(Instant::now());
    assert!(view.word.as_ref().expect("word").seen.is_some());
}

/// `y` and `n` answer from half a second after the drawing; `y` also that long after the change came on show.
#[test]
fn an_answer_is_taken_from_half_a_second_on() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut shown = view(dir.path());
    let now = Instant::now();
    let word = shown.word.as_mut().expect("word");
    word.since = now.checked_sub(TOO_SOON);
    word.seen = Some(now);
    shown.decide_word(true, now);
    assert!(shown.decided.is_empty(), "just come on show");
    shown.word.as_mut().expect("word").seen = now.checked_sub(TOO_SOON);
    shown.decide_word(true, now);
    assert_eq!(shown.decided.len(), 1);
    // The next one is drawn anew and gone to.
    assert!(
        shown
            .word
            .as_ref()
            .is_some_and(|word| word.go && word.on_screen.is_none())
    );
}

/// On a page that is not on show the first press goes there; so does `y` for a change not on show.
#[test]
fn an_answer_for_a_change_elsewhere_goes_there_first() {
    for (c, said) in [('n', "here it is: n again"), ('y', "the change is not on show")] {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut view = view(dir.path());
        view.pages = vec![PageSize { w: 600.0, h: 800.0 }; 2];
        view.lines.insert(1, view.lines[&0].clone());
        view.boxes.insert(1, view.boxes[&0].clone());
        view.lines.insert(0, vec!["a title".into()]);
        view.drawn_spans.clear();
        view.on_key(key(c));
        assert!(view.decided.is_empty(), "{c}");
        assert!(
            view.notice.as_deref().is_some_and(|n| n.starts_with(said)),
            "{:?}",
            view.notice
        );
        assert_eq!(view.goto, Some(1), "{c}");
    }
    // A change on show is refused at once.
    let dir = tempfile::tempdir().expect("tempdir");
    let mut view = view(dir.path());
    view.on_key(key('n'));
    assert_eq!(view.decided.len(), 1);
}

#[test]
fn a_saved_word_file_is_drawn_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut view = view(dir.path());
    let word = view.word.as_mut().expect("word");
    word.stamp = stamp_of(&word.file);
    view.next_check = None;
    view.check_file(Instant::now());
    assert!(!view.word.as_ref().expect("word").drawing(), "unchanged");
    fs::write(dir.path().join("report.docx"), "longer").expect("written");
    view.next_check = None;
    view.check_file(Instant::now());
    assert!(view.word.as_ref().expect("word").drawing());
    // Its answer is a change of the tab.
    let until = Instant::now() + Duration::from_secs(150);
    while !view.tick_shown(Instant::now(), true) {
        assert!(Instant::now() < until, "never drawn");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!view.word.as_ref().expect("word").drawing());
}

#[test]
fn a_copy_is_not_made_of_pages_that_hold_a_drawn_change() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut view = view(dir.path());
    view.path = Some(dir.path().join("drawn.pdf"));
    let word = view.word.as_mut().expect("word");
    word.proposals.clear();
    word.marked = true;
    view.export();
    assert!(
        view.notice
            .as_deref()
            .is_some_and(|n| n.starts_with("no copy: proposed")),
        "{:?}",
        view.notice
    );
}

/// What the operator decided since the last call comes with the answer to the next proposal.
#[test]
fn a_proposals_answer_carries_the_decisions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut view = view(dir.path());
    view.decided.push("refused in report.docx: \"x\"".into());
    let (reply, mut answer) = tokio::sync::oneshot::channel();
    let request = DocRequest {
        propose: Some(Change {
            file: dir.path().join("report.docx"),
            proposal: change("sixteen", "eight"),
            line: 0,
            whole: false,
        }),
        ..DocRequest::default()
    };
    view.take_call(DocCall::new(request, reply));
    let said = answer.try_recv().expect("answered");
    assert!(said.contains("refused in report.docx"), "{said}");
}

#[test]
fn a_save_of_a_drawn_word_file_says_the_marks_are_not_in_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut view = view(dir.path());
    view.saving = Some(Vec::new());
    view.save_done(Ok(Reply {
        id: 1,
        ok: true,
        ..Reply::default()
    }));
    assert!(
        view.notice
            .as_deref()
            .is_some_and(|n| n.starts_with("saved with the drawing of")),
        "{:?}",
        view.notice
    );
}

/// A drawing goes to its change when one was asked for, and else leaves the page where it is.
#[test]
fn a_drawing_goes_to_the_change_only_when_asked() {
    for (go, asked) in [(true, 1), (false, 0)] {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut view = view(dir.path());
        let word = view.word.as_mut().expect("word");
        word.go = go;
        let first = (word.proposals[0].clone(), "sixteen".to_owned());
        word.answer_drawing(dir.path().join("drawn.pdf"), Some(first));
        assert!(view.drain_word());
        assert_eq!(view.unread.len(), asked, "{go}");
    }
}
