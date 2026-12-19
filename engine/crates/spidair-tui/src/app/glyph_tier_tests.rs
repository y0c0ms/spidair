//! The glyph tiers on the screen: the unicode tier draws only characters of the console repertoire, the ascii tier only
//! ASCII. The welcome, the side tab strip, the footer and the prompt frame are drawn as the operator sees them, through
//! [`App::draw`] on a `TestBackend`.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_testkit::repertoire::in_repertoire;

use super::App;
use crate::prompt_frame::icons::IconMode;
use crate::theme::Theme;

const SCREEN: (u16, u16) = (100, 30);

/// The whole screen of a fresh App in `mode`, one string per row.
fn screen(mode: IconMode) -> Vec<String> {
    let (width, height) = SCREEN;
    let mut app = App::new(Theme::default());
    app.set_icon_mode(mode);
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect()
}

/// The first character of the screen that the unicode tier may not draw, with its row.
fn outside_repertoire(rows: &[String]) -> Option<(usize, char)> {
    rows.iter()
        .enumerate()
        .find_map(|(y, row)| row.chars().find(|&c| !in_repertoire(c)).map(|c| (y, c)))
}

#[test]
fn unicode_screen_writes_only_console_characters() {
    let rows = screen(IconMode::Unicode);
    assert_eq!(outside_repertoire(&rows), None, "{}", rows.join("\n"));
}

#[test]
fn ascii_screen_writes_only_ascii() {
    let rows = screen(IconMode::Ascii);
    let stray = rows
        .iter()
        .enumerate()
        .find_map(|(y, row)| row.chars().find(|c| !c.is_ascii()).map(|c| (y, c)));
    assert_eq!(stray, None, "{}", rows.join("\n"));
}
