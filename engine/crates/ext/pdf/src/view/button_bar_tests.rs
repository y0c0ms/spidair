use crossterm::event::KeyCode;
use spidair_pdf::wire::PageSize;
use spidair_tui::panel::side::SideView;
use spidair_tui::prompt_frame::icons::IconMode;

use super::super::PdfView;
use super::super::marking_tests::{click, key, keys, paint, view_in};

fn forty_pages(dir: &tempfile::TempDir) -> PdfView {
    let mut view = view_in(dir);
    view.pages = vec![PageSize { w: 612.0, h: 792.0 }; 40];
    view.top = 0;
    paint(&mut view, IconMode::Unicode);
    view
}

/// Clicks the first cell that reads `text`, and draws again.
fn press(view: &mut PdfView, text: &str) {
    let screen = paint(view, IconMode::Unicode);
    let (row, byte) = screen
        .iter()
        .enumerate()
        .find_map(|(row, line)| Some((row, line.find(text)?)))
        .unwrap_or_else(|| panic!("no {text:?} in {screen:#?}"));
    let column = screen[row][..byte].chars().count();
    click(
        view,
        (
            u16::try_from(column).expect("a column"),
            u16::try_from(row).expect("a row"),
        ),
    );
    paint(view, IconMode::Unicode);
}

fn shown(view: &mut PdfView) -> String {
    paint(view, IconMode::Unicode).join("\n")
}

#[test]
fn the_page_counter_is_shown_and_its_arrows_turn_the_page() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = forty_pages(&dir);
    assert!(shown(&mut view).contains("page 1 / 40 g"));
    press(&mut view, ". ›");
    assert!(shown(&mut view).contains("page 2 / 40 g"));
    press(&mut view, "‹ ,");
    assert!(shown(&mut view).contains("page 1 / 40 g"));
    keys(&mut view, "..");
    assert!(shown(&mut view).contains("page 3 / 40 g"));
}

#[test]
fn a_click_on_the_counter_takes_a_page_number_that_enter_jumps_to() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = forty_pages(&dir);
    press(&mut view, "page 1 / 40");
    assert!(view.modal() && view.takes_esc());
    keys(&mut view, "17");
    assert!(shown(&mut view).contains("page 17_ / 40"));
    key(&mut view, KeyCode::Enter);
    assert!(shown(&mut view).contains("page 17 / 40 g"));
    keys(&mut view, "g9");
    key(&mut view, KeyCode::Esc);
    assert!(shown(&mut view).contains("page 17 / 40 g"));
    keys(&mut view, "5g");
    assert!(
        shown(&mut view).contains("page 5 / 40 g"),
        "a number then g still jumps"
    );
}

#[test]
fn every_action_of_scroll_mode_is_a_button_with_its_key() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = forty_pages(&dir);
    let screen = shown(&mut view);
    for text in [
        "zoom -",
        "zoom +",
        "fit ctrl0",
        "Text t",
        "Send page ⏎",
        "Open o",
        "Undo u",
        "Redo U",
    ] {
        assert!(screen.contains(text), "{text:?} in {screen}");
    }
    let was = view.zoom;
    press(&mut view, "zoom +");
    assert!(view.zoom > was);
}
