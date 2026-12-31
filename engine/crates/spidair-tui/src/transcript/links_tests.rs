use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::json;
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message, StopReason, ToolOutput, UserMessage};

use super::Transcript;
use super::links::{Marks, hints};
use crate::component::Component;
use crate::links::scan::Mark;
use crate::theme::{Theme, Token};

fn says(text: &str) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::text(text)],
            stop_reason: StopReason::Stop,
            ..AssistantMessage::default()
        })),
    }
}

/// The places of a transcript drawn `width` columns wide, and what the screen shows in the cells of each.
fn places(transcript: &mut Transcript, width: u16, height: u16) -> Vec<(String, String)> {
    let area = Rect::new(2, 1, width, height);
    let mut buf = Buffer::empty(Rect::new(0, 0, width + 4, height + 2));
    transcript.render(area, &mut buf, &Theme::default());
    let mut out = Vec::new();
    for piece in transcript.path_text() {
        for named in &piece.named {
            let cells = piece.flow.cells(&named.span);
            let drawn: Vec<String> = cells
                .iter()
                .map(|cells| cells.positions().map(|pos| buf[pos].symbol()).collect())
                .collect();
            out.push((named.ask.text.clone(), drawn.join("+")));
        }
    }
    out
}

fn answer(text: &str, width: u16) -> Vec<(String, String)> {
    let mut transcript = Transcript::new();
    transcript.push(&says(text), Instant::now());
    places(&mut transcript, width, 30)
}

fn pairs(places: &[(&str, &str)]) -> Vec<(String, String)> {
    places.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect()
}

#[test]
fn an_answer_names_its_paths_where_they_are_drawn() {
    let text = "Look at src/a.rs:4.\n\n- in `my dir/b.rs`\n\n> quoted src/c.rs\n\n```sh\ncat src/d.rs\n```";
    let found = answer(text, 60);
    assert_eq!(
        found,
        pairs(&[
            ("src/a.rs:4", "src/a.rs:4"),
            ("my dir/b.rs", "my dir/b.rs"),
            ("dir/b.rs", "dir/b.rs"),
            ("src/c.rs", "src/c.rs"),
            ("src/d.rs", "src/d.rs"),
        ])
    );
}

#[test]
fn a_path_wrapped_over_rows_is_one() {
    let path = "src/a/very/long/path/that/does/not/fit/in/one/row.rs";
    let wrapped = |found: &[(String, String)], what: &str| {
        let (_, drawn) = found
            .iter()
            .find(|(text, _)| text == path)
            .unwrap_or_else(|| panic!("{what}: {found:?}"));
        assert!(drawn.contains('+'), "{what}: it is on several rows: {drawn}");
        assert_eq!(drawn.replace('+', ""), path, "{what}");
    };
    wrapped(&answer(&format!("See {path} now"), 24), "a paragraph");
    wrapped(&answer(&format!("See `{path}` now"), 24), "code");
    wrapped(&answer(&format!("- one\n- {path}"), 24), "a list");
    wrapped(&answer(&format!("> {path}"), 24), "a quote");
    wrapped(&answer(&format!("```\nx {path}\n```"), 24), "a code block");
}

#[test]
fn a_path_with_spaces_and_accents_in_code_is_one_over_its_wraps() {
    let path = r"C:\Users\José Müller\Os Meus Documentos\relatório final.txt";
    let found = answer(&format!("It is in `{path}`."), 40);
    let (text, drawn) = &found[0];
    assert_eq!(text, path);
    // A space at the end of a row is not drawn.
    assert_eq!(drawn.replace('+', " "), path);
    // In plain text the first word alone is all that can be looked for.
    let plain = answer("It is in C:\\Users\\José Müller\\Os Meus.txt now", 80);
    assert_eq!(plain[0].0, "C:\\Users\\José", "{plain:?}");
}

#[test]
fn a_path_in_a_cell_of_a_table_is_read_down_its_column() {
    let text =
        "| file | why |\n|---|---|\n| `src/net/client_with_a_name.rs` | see src/other/long_file.rs |\n| b.rs | no |";
    let found = answer(text, 36);
    let texts: Vec<&str> = found.iter().map(|(text, _)| text.as_str()).collect();
    assert!(texts.contains(&"src/net/client_with_a_name.rs"), "{found:?}");
    assert!(texts.contains(&"src/other/long_file.rs"), "{found:?}");
    assert!(texts.contains(&"b.rs"), "{found:?}");
    assert!(found.iter().all(|(_, drawn)| !drawn.contains('│')), "{found:?}");
}

/// Markdown reads `\.` and `\_` as escapes: in a path from a Windows drive the backslash stays, elsewhere it goes.
#[test]
fn a_windows_path_keeps_its_backslashes_in_plain_text() {
    for path in [r"C:\Users\me\.config\a.txt", r"d:\_old\.x\(1)\a.txt", r"C:/x\.y"] {
        let drawn = answer(&format!("It is (in {path}) now"), 80).remove(0).0;
        let kept = if path.contains('/') { "C:/x.y" } else { path };
        assert_eq!(drawn, kept);
    }
    let rows = |text: &str| -> String {
        let lines = crate::markdown::render(text, 80, &Theme::default());
        lines.iter().map(ToString::to_string).collect()
    };
    assert_eq!(rows(r"a \*star\* and C: \_x and \.y"), "a *star* and C: _x and .y");
    assert_eq!(rows(r"note:\_x and http:\.y"), "note:_x and http:.y", "no drive");
    assert_eq!(rows(r"C:\\Users\\me"), r"C:\Users\me", "an escaped backslash is one");
    assert_eq!(rows("`C:\\.x`"), r"C:\.x");
}

fn call(name: &str, args: serde_json::Value) -> Transcript {
    let mut transcript = Transcript::new();
    let id = "c1".to_owned();
    let now = Instant::now();
    transcript.push(
        &AgentEvent::ToolExecutionStart {
            tool_call_id: id.clone(),
            tool_name: name.to_owned(),
            args,
        },
        now,
    );
    transcript.push(
        &AgentEvent::ToolExecutionEnd {
            tool_call_id: id,
            tool_name: name.to_owned(),
            result: ToolOutput::text("src/in/the/output.rs"),
            duration_ms: Some(5),
        },
        now,
    );
    transcript
}

#[test]
fn the_header_of_a_file_tool_names_its_file() {
    let read = json!({ "path": "src/a b.rs", "offset": 120, "limit": 56 });
    assert_eq!(
        places(&mut call("read", read), 60, 10),
        pairs(&[("src/a b.rs:120", "src/a b.rs:120-175")])
    );
    let edit = json!({ "file_path": "/w/src/día.rs", "edits": [] });
    assert_eq!(
        places(&mut call("edit", edit), 60, 10),
        pairs(&[("/w/src/día.rs", "/w/src/día.rs")])
    );
    let write = json!({ "path": "src/a.rs", "content": "x" });
    assert_eq!(
        places(&mut call("write", write), 60, 10),
        pairs(&[("src/a.rs", "src/a.rs")])
    );
    // A command's text and output stay as they are.
    assert_eq!(
        places(&mut call("bash", json!({ "command": "cat src/a.rs" })), 60, 10),
        []
    );
    assert_eq!(
        places(&mut call("grep", json!({ "pattern": "x", "path": "src/a.rs" })), 60, 10),
        []
    );
    assert_eq!(places(&mut call("read", json!({ "path": "" })), 60, 10), []);
}

#[test]
fn a_header_that_is_cut_still_names_the_whole_path() {
    let path = "/a/very/long/path/that/does/not/fit/into/the/header/of/the/call.rs";
    let found = places(&mut call("read", json!({ "path": path })), 30, 10);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0, path);
    assert!(
        found[0].1.starts_with("/a/very/long") && found[0].1.ends_with('…'),
        "{found:?}"
    );
}

#[test]
fn what_the_user_wrote_is_no_link() {
    let mut transcript = Transcript::new();
    let user = AgentEvent::MessageEnd {
        message: Box::new(Message::User(UserMessage::new("read src/a.rs".to_owned()))),
    };
    assert!(transcript.path_text().is_empty(), "nothing was drawn yet");
    transcript.push(&user, Instant::now());
    assert_eq!(places(&mut transcript, 60, 10), []);
}

#[test]
fn a_scrolled_answer_names_what_is_on_the_screen() {
    let path = "src/a/very/long/path/that/does/not/fit/in/one/row.rs";
    let filler = "word\n\n".repeat(20);
    let mut transcript = Transcript::new();
    transcript.push(
        &says(&format!("far/above.rs\n\n{filler}{path}\n\nlast")),
        Instant::now(),
    );
    // The last rows: the end of the path, a blank row, `last`.
    let found = places(&mut transcript, 26, 3);
    let (_, drawn) = found
        .iter()
        .find(|(text, _)| text == path)
        .unwrap_or_else(|| panic!("{found:?}"));
    assert!(path.ends_with(drawn.as_str()) && drawn.len() < path.len(), "{drawn}");
    assert!(!found.iter().any(|(text, _)| text == "far/above.rs"), "{found:?}");
}

#[test]
fn what_is_far_below_the_screen_is_not_read() {
    let filler = "word\n\n".repeat(30);
    let mut transcript = Transcript::new();
    transcript.push(
        &says(&format!("near/top.rs\n\n{filler}far/below.rs\n\n{filler}")),
        Instant::now(),
    );
    places(&mut transcript, 30, 20);
    transcript.scroll_to_top();
    let texts: Vec<String> = places(&mut transcript, 30, 20)
        .into_iter()
        .map(|(text, _)| text)
        .collect();
    assert_eq!(texts, ["near/top.rs"]);
}

#[test]
fn code_and_links_are_known_by_how_the_theme_draws_them() {
    let theme = Theme::default();
    let marks = Marks::of(&theme);
    let link = theme.fg(Token::MdLink);
    for (style, mark) in [
        (theme.fg(Token::MdCode), Mark::Code),
        (link.add_modifier(Modifier::UNDERLINED), Mark::Label),
        (link, Mark::Plain),
        (
            Style::new().fg(Color::Rgb(1, 2, 3)).add_modifier(Modifier::UNDERLINED),
            Mark::Plain,
        ),
        (Style::new(), Mark::Plain),
    ] {
        assert_eq!(marks.mark(&style), mark, "{style:?}");
    }
}

#[test]
fn a_row_of_prose_is_not_read_for_paths() {
    let marks = Marks::of(&Theme::default());
    let hinted = |text: &str| hints(&Line::raw(text.to_owned()), &marks);
    for prose in ["plain words and more", "One. Two. Three.", "wait..."] {
        assert!(!hinted(prose), "{prose}");
    }
    for path in ["see main.rs", "a/b", r"a\b"] {
        assert!(hinted(path), "{path}");
    }
    let code = Line::from(Span::styled("src", Theme::default().fg(Token::MdCode)));
    assert!(hints(&code, &marks), "a name alone, in code");
}
