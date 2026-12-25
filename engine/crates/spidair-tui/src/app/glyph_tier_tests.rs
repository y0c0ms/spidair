//! The glyph tiers on the screen: the unicode tier draws only characters of the console repertoire, the ascii tier only
//! ASCII. The welcome, the side tab strip, the footer and the prompt frame are drawn as the operator sees them, through
//! [`App::draw`] on a `TestBackend`.

use std::time::Instant;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use spidair_testkit::repertoire::in_repertoire;
use spidair_types::{AgentEvent, Message, UserMessage};

use super::App;
use crate::app::UiRequest;
use crate::prompt_frame::icons::{IconMode, glyphs};
use crate::theme::Theme;

const SCREEN: (u16, u16) = (100, 30);

/// The whole screen of `app`, one string per row.
fn rows_of(app: &mut App) -> Vec<String> {
    let (width, height) = SCREEN;
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect()
}

/// The whole screen of a fresh App in `mode`, one string per row.
fn screen(mode: IconMode) -> Vec<String> {
    let mut app = App::new(Theme::default());
    app.set_icon_mode(mode);
    rows_of(&mut app)
}

/// The glyph in front of the name of a bash call on the screen, if a row shows one.
fn bash_spinner(rows: &[String]) -> Option<String> {
    rows.iter().find_map(|row| {
        let (before, _) = row.split_once(" bash")?;
        before.chars().last().map(String::from)
    })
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

/// A conversation that opens with a running bash call, replaced in as a resumed session is (the restart's path).
#[test]
fn a_replaced_transcript_draws_its_running_call_in_the_icon_mode() {
    let mut app = App::new(Theme::default());
    app.set_icon_mode(IconMode::Nerd);
    app.handle_ui(
        UiRequest::ReplaceTranscript(vec![
            AgentEvent::MessageEnd {
                message: Box::new(Message::User(UserMessage::new("run the tests".to_owned()))),
            },
            AgentEvent::ToolExecutionStart {
                tool_call_id: "b1".into(),
                tool_name: "bash".into(),
                args: json!({ "command": "cargo test" }),
            },
        ]),
        Instant::now(),
    );
    let rows = rows_of(&mut app);
    let nerd = glyphs(IconMode::Nerd).spinner;
    assert!(
        bash_spinner(&rows).is_some_and(|spinner| nerd.contains(&spinner.as_str())),
        "the running call's spinner is not the nerd set:\n{}",
        rows.join("\n")
    );
}
