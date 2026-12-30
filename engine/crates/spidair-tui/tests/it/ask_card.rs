//! The `ask_user_question` card in the transcript: the call line and question rows while asking, the answer receipt
//! once answered (rpiv's `view/transcript.ts`), and plain fallbacks for malformed arguments or details.

use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::{Value, json};
use spidair_tui::transcript::Transcript;
use spidair_tui::{Component, Theme};
use spidair_types::{AgentEvent, ToolOutput};

const CALL: &str = "ask-1";

/// Two questions, the first with a recommended option, as the model sends them.
fn args() -> Value {
    json!({"questions": [
        {"question": "Which database should the project use?", "header": "Database", "multiSelect": false,
         "options": [
            {"label": "Postgres (Recommended)", "description": "Relational, robust, needs a server"},
            {"label": "SQLite", "description": "Embedded, zero setup"}]},
        {"question": "Which features should the first release include?", "header": "Features", "multiSelect": true,
         "options": [
            {"label": "Auth", "description": "Login and sessions"},
            {"label": "Search", "description": "Full-text search"}]}
    ]})
}

fn start(args: Value) -> AgentEvent {
    AgentEvent::ToolExecutionStart {
        tool_call_id: CALL.into(),
        tool_name: "ask_user_question".into(),
        args,
    }
}

fn end(result: ToolOutput) -> AgentEvent {
    AgentEvent::ToolExecutionEnd {
        tool_call_id: CALL.into(),
        tool_name: "ask_user_question".into(),
        result,
        duration_ms: None,
    }
}

/// The result the tool returns: the answer text the model reads, and the answers as details.
fn answered(answers: &Value) -> ToolOutput {
    ToolOutput::text("User has answered your questions.").with_details(json!({"answers": answers, "cancelled": false}))
}

/// The transcript with `events` pushed, as text at `width` x `height`.
fn screen_of(events: &[AgentEvent], width: u16, height: u16, expanded: bool) -> String {
    let mut t = Transcript::new();
    let now = Instant::now();
    for ev in events {
        t.push(ev, now);
    }
    t.set_tools_expanded(expanded);
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    t.render(area, &mut buf, &Theme::default());
    text(&buf)
}

fn text(buf: &Buffer) -> String {
    let area = buf.area;
    let rows: Vec<String> = (0..area.height)
        .map(|y| {
            // The scrollbar's column is not the card's text: leave it out when it is there.
            let bar = area.width > 0 && matches!(buf[(area.width - 1, y)].symbol(), "░" | "█");
            let columns = if bar { area.width - 1 } else { area.width };
            let row: String = (0..columns).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect();
    rows.join("\n").trim_end().to_owned()
}

/// Lines of the card without the transcript's one-column pad, blank lines dropped.
fn card_lines(screen: &str) -> Vec<&str> {
    screen
        .lines()
        .map(|l| l.trim_end().strip_prefix(' ').unwrap_or(l.trim_end()))
        .filter(|l| !l.trim().is_empty())
        .collect()
}

/// The asking view must not leak the arguments' JSON: no braces, quotes or argument keys.
fn assert_no_raw_json(screen: &str) {
    for needle in ['{', '}', '"'] {
        assert!(!screen.contains(needle), "raw JSON {needle:?} in:\n{screen}");
    }
    for key in ["multiSelect", "options", "questions", "description", "label"] {
        assert!(!screen.contains(key), "raw key {key} in:\n{screen}");
    }
}

#[test]
fn asking_shows_chips_and_question_titles_not_json() {
    let screen = screen_of(&[start(args())], 80, 12, false);
    let lines = card_lines(&screen);
    assert_eq!(lines[0], "Ask Database · Features");
    assert_eq!(lines[1], "  Database  Which database should the project use?");
    assert_eq!(lines[2], "  Features  Which features should the first release include?");
    assert_no_raw_json(&screen);
}

#[test]
fn asking_before_the_call_is_complete_shows_only_the_title() {
    let screen = screen_of(&[start(json!({}))], 80, 6, false);
    assert_eq!(card_lines(&screen), vec!["Ask"]);
    assert_no_raw_json(&screen);
}

#[test]
fn double_encoded_questions_still_show_their_chips() {
    let encoded = json!({"questions": args()["questions"].to_string()});
    let screen = screen_of(&[start(encoded)], 80, 12, false);
    assert_eq!(card_lines(&screen)[0], "Ask Database · Features");
    assert_no_raw_json(&screen);
}

#[test]
fn several_answers_form_an_aligned_table() {
    let answers = json!([
        {"questionIndex": 0, "question": "Which database should the project use?", "kind": "option",
         "answer": "Postgres"},
        {"questionIndex": 1, "question": "Which features should the first release include?", "kind": "multi",
         "answer": null, "selected": ["Auth", "Search"]}
    ]);
    let screen = screen_of(&[start(args()), end(answered(&answers))], 80, 12, false);
    let lines = card_lines(&screen);
    assert_eq!(lines[0], "Ask Database · Features");
    assert_eq!(lines[1], "  Database  Postgres");
    assert_eq!(lines[2], "  Features  Auth, Search");
    assert!(
        !screen.contains("Which database"),
        "question text only when expanded:\n{screen}"
    );
}

#[test]
fn expanded_table_shows_each_question_under_its_answer() {
    let answers = json!([
        {"questionIndex": 0, "question": "Which database should the project use?", "kind": "option",
         "answer": "SQLite"},
        {"questionIndex": 1, "question": "Which features should the first release include?", "kind": "custom",
         "answer": "CSV only"}
    ]);
    let screen = screen_of(&[start(args()), end(answered(&answers))], 80, 14, true);
    let lines = card_lines(&screen);
    assert_eq!(lines[1], "  Database  SQLite");
    assert_eq!(lines[2], "            Which database should the project use?");
    assert_eq!(lines[3], "  Features  \"CSV only\"");
    assert_eq!(lines[4], "            Which features should the first release include?");
}

#[test]
fn single_question_is_one_check_line_with_its_note() {
    let one = json!({"questions": [args()["questions"][0].clone()]});
    let answers = json!([
        {"questionIndex": 0, "question": "Which database should the project use?", "kind": "option",
         "answer": "SQLite", "notes": "for the prototype"}
    ]);
    let screen = screen_of(&[start(one), end(answered(&answers))], 80, 10, false);
    let lines = card_lines(&screen);
    assert_eq!(lines[1], "✓ SQLite");
    assert_eq!(lines[2], "  ✎ for the prototype");
}

#[test]
fn expanded_single_question_shows_question_and_preview() {
    let one = json!({"questions": [args()["questions"][0].clone()]});
    let answers = json!([
        {"questionIndex": 0, "question": "Which database should the project use?", "kind": "option",
         "answer": "SQLite", "preview": "```\nfile.db\n```"}
    ]);
    let screen = screen_of(&[start(one), end(answered(&answers))], 80, 12, true);
    let lines = card_lines(&screen);
    assert_eq!(lines[1], "✓ SQLite");
    assert_eq!(lines[2], "  Which database should the project use?");
    assert_eq!(lines[3], "  │ file.db");
}

#[test]
fn recommended_suffix_is_not_part_of_the_answer_and_empty_answers_say_no_input() {
    let answers = json!([
        {"questionIndex": 0, "question": "Which database should the project use?", "kind": "option",
         "answer": "Postgres (Recommended)"},
        {"questionIndex": 1, "question": "Which features should the first release include?", "kind": "multi",
         "selected": [], "answer": ""}
    ]);
    let screen = screen_of(&[start(args()), end(answered(&answers))], 80, 12, false);
    let lines = card_lines(&screen);
    assert_eq!(lines[1], "  Database  Postgres");
    assert_eq!(lines[2], "  Features  (no input)");
}

#[test]
fn unanswered_question_says_not_answered() {
    let answers = json!([
        {"questionIndex": 0, "question": "Which database should the project use?", "kind": "option",
         "answer": "SQLite"}
    ]);
    let screen = screen_of(&[start(args()), end(answered(&answers))], 80, 12, false);
    assert!(screen.contains("  Features  not answered"), "{screen}");
}

#[test]
fn declined_questionnaire_says_no_answer() {
    let declined =
        ToolOutput::text("User declined to answer questions").with_details(json!({"answers": [], "cancelled": true}));
    let screen = screen_of(&[start(args()), end(declined)], 80, 10, false);
    assert_eq!(card_lines(&screen).last().copied(), Some("✗ no answer"));
}

#[test]
fn rejected_call_shows_the_first_line_of_the_error() {
    let rejected = ToolOutput::text("Error: At most 4 questions are allowed per invocation\nmore")
        .with_details(json!({"answers": [], "cancelled": true, "error": "too_many_questions"}));
    let screen = screen_of(&[start(args()), end(rejected)], 80, 10, false);
    assert_eq!(
        card_lines(&screen).last().copied(),
        Some("✗ Error: At most 4 questions are allowed per invocation")
    );
}

#[test]
fn a_failed_tool_result_is_an_error_line_too() {
    let failed = ToolOutput {
        is_error: true,
        ..ToolOutput::text("Error: UI not available (running in non-interactive mode)")
    };
    let screen = screen_of(&[start(args()), end(failed)], 80, 10, false);
    assert!(screen.contains("✗ Error: UI not available"), "{screen}");
}

#[test]
fn result_without_readable_details_is_a_plain_check() {
    let bare = ToolOutput::text("ok").with_details(json!({"answers": "not a list"}));
    let screen = screen_of(&[start(args()), end(bare)], 80, 10, false);
    assert_eq!(card_lines(&screen).last().copied(), Some("✓"));
}

#[test]
fn partial_output_while_asking_is_not_a_receipt() {
    let partial = AgentEvent::ToolExecutionUpdate {
        tool_call_id: CALL.into(),
        tool_name: "ask_user_question".into(),
        partial_result: ToolOutput::text("still waiting"),
    };
    let screen = screen_of(&[start(args()), partial], 80, 12, false);
    assert!(!screen.contains("✓") && !screen.contains("still waiting"), "{screen}");
    assert_eq!(
        card_lines(&screen)[1],
        "  Database  Which database should the project use?"
    );
}

#[test]
fn malformed_arguments_fall_back_to_a_plain_title() {
    for bad in [
        json!({"questions": 5}),
        json!({"questions": "not json"}),
        json!({"questions": [1, "two", null]}),
        json!({"questions": [{"header": 7, "question": ["x"]}]}),
        json!("just a string"),
        json!(null),
    ] {
        let screen = screen_of(&[start(bad.clone())], 80, 6, false);
        assert_eq!(card_lines(&screen), vec!["Ask"], "{bad} gave:\n{screen}");
    }
}

#[test]
fn malformed_arguments_with_a_result_still_render_the_answer() {
    let answers = json!([{"questionIndex": 0, "question": "q", "kind": "option", "answer": "yes"}]);
    let screen = screen_of(&[start(json!({"questions": 5})), end(answered(&answers))], 80, 8, false);
    assert_eq!(card_lines(&screen).last().copied(), Some("✓ yes"));
}

#[test]
fn narrow_widths_wrap_without_panicking() {
    let answers = json!([
        {"questionIndex": 0, "question": "Which database should the project use?", "kind": "option",
         "answer": "Postgres"},
        {"questionIndex": 1, "question": "Which features should the first release include?", "kind": "multi",
         "selected": ["Auth", "Search"]}
    ]);
    let events = [start(args()), end(answered(&answers))];
    for width in [1, 2, 3, 5, 8, 10, 18] {
        // Tall enough for the wrapped card: the transcript follows its tail.
        let screen = screen_of(&events, width, 80, true);
        // Below a few columns the transcript's pad and gutter take nearly everything; only no-panic is asserted there.
        if width >= 8 {
            assert!(!screen.trim().is_empty(), "width {width} drew nothing");
            assert_no_raw_json(&screen);
        }
    }
}

#[test]
fn chip_column_is_padded_to_the_longest_header() {
    let answers = json!([
        {"questionIndex": 0, "question": "a", "kind": "option", "answer": "x"},
        {"questionIndex": 1, "question": "b", "kind": "option", "answer": "y"}
    ]);
    let flat = json!({"questions": [
        {"question": "a", "header": "Go", "options": []},
        {"question": "b", "header": "Longer", "options": []}
    ]});
    let screen = screen_of(&[start(flat), end(answered(&answers))], 80, 8, false);
    let lines = card_lines(&screen);
    assert_eq!(lines[1], "  Go      x");
    assert_eq!(lines[2], "  Longer  y");
}
