//! The work view of the transcript (Node's extensions/view-mode, rendered in spidair-tui): one snapshot per message
//! type, the cases of Node's index.test.ts that concern the rendering, and the bound on a collapsed call.

use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use serde_json::{Value, json};
use spidair_tui::prompt_frame::icons::{IconMode, glyphs};
use spidair_tui::transcript::Transcript;
use spidair_tui::{Component, Theme, Token};
use spidair_types::{
    AgentEvent, AssistantMessage, ContentBlock, Message, StopReason, ThinkingContent, ToolOutput, UserMessage,
};

/// Renders `t` into a `width` x `height` buffer.
fn draw(t: &mut Transcript, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    t.render(area, &mut buf, &Theme::default());
    buf
}

/// The buffer as text, one line per row, trailing blanks trimmed.
fn text(buf: &Buffer) -> String {
    let area = buf.area;
    let rows: Vec<String> = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect();
    rows.join("\n").trim_end().to_owned()
}

fn screen(t: &mut Transcript, width: u16, height: u16) -> String {
    text(&draw(t, width, height))
}

/// The rows of the screen with the blank rows dropped.
fn shown(t: &mut Transcript, width: u16, height: u16) -> Vec<String> {
    screen(t, width, height)
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

fn ev_user(text: &str) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(Message::User(UserMessage::new(text))),
    }
}

fn assistant_end(content: Vec<ContentBlock>, stop_reason: StopReason, error: Option<&str>) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(AssistantMessage {
            content,
            stop_reason,
            error_message: error.map(str::to_owned),
            ..AssistantMessage::default()
        })),
    }
}

fn start(id: &str, name: &str, args: Value) -> AgentEvent {
    AgentEvent::ToolExecutionStart {
        tool_call_id: id.into(),
        tool_name: name.into(),
        args,
    }
}

fn end(id: &str, name: &str, result: ToolOutput) -> AgentEvent {
    AgentEvent::ToolExecutionEnd {
        tool_call_id: id.into(),
        tool_name: name.into(),
        result,
        duration_ms: None,
    }
}

fn partial(id: &str, name: &str, output: &str) -> AgentEvent {
    AgentEvent::ToolExecutionUpdate {
        tool_call_id: id.into(),
        tool_name: name.into(),
        partial_result: ToolOutput::text(output),
    }
}

/// `row 1` to `row n`, one per line.
fn numbered_lines(n: usize) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for i in 1..=n {
        let _ = writeln!(out, "row {i}");
    }
    out
}

fn thinking(text: &str) -> ContentBlock {
    ContentBlock::Thinking(ThinkingContent {
        thinking: text.into(),
        ..Default::default()
    })
}

/// The colour of the glyph in the row that holds `needle`: the first `•` or spinner cell after the box corner.
fn glyph_color(buf: &Buffer, row_has: &str) -> Option<Color> {
    let area = buf.area;
    let spinner = glyphs(IconMode::Unicode).spinner;
    let row = (0..area.height).find(|&y| text_row(buf, y).contains(row_has))?;
    (0..area.width).find_map(|x| {
        let cell = &buf[(x, row)];
        (cell.symbol() == "•" || spinner.contains(&cell.symbol())).then_some(cell.fg)
    })
}

fn text_row(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

// --- One snapshot per message type --------------------------------------------------------------------------------

#[test]
fn view_assistant_text_is_plain_markdown() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(
        &assistant_end(
            vec![ContentBlock::text("Done: **three** files changed, see `src/lib.rs`.")],
            StopReason::Stop,
            None,
        ),
        now,
    );
    insta::assert_snapshot!(screen(&mut t, 60, 6));
}

#[test]
fn view_thinking_shown_and_hidden() {
    let mut t = Transcript::new();
    t.set_show_thinking(true);
    let now = Instant::now();
    t.push(
        &assistant_end(
            vec![
                thinking("Check the parser first. Then the lexer."),
                ContentBlock::text("Answer."),
            ],
            StopReason::Stop,
            None,
        ),
        now,
    );
    insta::assert_snapshot!("thinking_shown", screen(&mut t, 60, 8));
    t.set_show_thinking(false);
    insta::assert_snapshot!("thinking_hidden", screen(&mut t, 60, 8));
}

#[test]
fn view_notices_carry_their_level_mark() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push_note("Plan approved; plan mode is off.", Token::Muted, now);
    t.push_note("Context is 80% full.", Token::Warning, now);
    t.push(&assistant_end(vec![], StopReason::Error, Some("overloaded")), now);
    insta::assert_snapshot!(screen(&mut t, 60, 8));
}

#[test]
fn view_tool_call_bash_box_running_and_done() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(
        &start(
            "b1",
            "bash",
            json!({ "command": "cargo test -p spidair-tui", "timeout": 120 }),
        ),
        now,
    );
    t.push(
        &partial("b1", "bash", "compiling a\ncompiling b\nrunning 42 tests"),
        now,
    );
    insta::assert_snapshot!("tool_call_bash_running", screen(&mut t, 60, 8));
    let output = "running 42 tests\ntest a ... ok\ntest b ... ok\n\ntest result: ok. 42 passed";
    t.push(
        &end("b1", "bash", ToolOutput::text(output)),
        now + Duration::from_secs(4),
    );
    insta::assert_snapshot!("tool_call_bash_done", screen(&mut t, 60, 10));
}

#[test]
fn view_tool_call_subagent_row() {
    let mut t = Transcript::new();
    let now = Instant::now();
    let args = json!({ "agent": "spidair-worker", "model": "anthropic/claude-haiku-5-5", "task": "Fix the effort ladder.\nRun only its tests." });
    t.push(&start("s1", "subagent", args), now);
    insta::assert_snapshot!("tool_call_subagent_running", screen(&mut t, 80, 4));
    let details = json!({ "results": [{ "progress": { "toolCount": 7, "tokens": 8200, "durationMs": 19400 } }] });
    t.push(
        &end("s1", "subagent", ToolOutput::text("Fixed.").with_details(details)),
        now + Duration::from_secs(19),
    );
    insta::assert_snapshot!("tool_call_subagent_done", screen(&mut t, 80, 6));
}

// A spawn's call ends with a job's receipt while its runs work: the row says it started in the background, not `Done`, and
// goes on saying so while the job's updates put the run tree under it.
#[test]
fn a_subagent_call_with_a_job_says_started_in_background_while_its_tree_updates() {
    let mut t = Transcript::new();
    let now = Instant::now();
    let args = json!({ "agent": "scout", "task": "look around" });
    t.push(&start("s", "subagent", args), now);
    let mut receipt = ToolOutput::text("Started run-1 (scout). The result arrives as a message.");
    receipt.details = Some(json!({ "jobId": "job-1" }));
    t.push(&end("s", "subagent", receipt), now);
    let out = screen(&mut t, 90, 12);
    assert!(out.contains("Started in background") && !out.contains("Done"), "{out}");
    t.push(&partial("s", "subagent", "run-1 scout running"), now);
    let out = screen(&mut t, 90, 12);
    assert!(
        out.contains("Started in background") && out.contains("run-1 scout running") && !out.contains("Done"),
        "{out}"
    );
}

#[test]
fn view_tool_call_read_is_its_header_only() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(
        &start("r1", "read", json!({ "path": "src/lib.rs", "offset": 10, "limit": 5 })),
        now,
    );
    t.push(&end("r1", "read", ToolOutput::text("a\nb\nc")), now);
    insta::assert_snapshot!(screen(&mut t, 60, 4));
}

#[test]
fn view_tool_results_error_and_success() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(&start("g1", "grep", json!({ "pattern": "todo", "path": "src" })), now);
    t.push(
        &end("g1", "grep", ToolOutput::error("no such path\nsearched 0 files")),
        now,
    );
    t.push(&start("g2", "grep", json!({ "pattern": "fn" })), now);
    t.push(&end("g2", "grep", ToolOutput::text("1\n2\n3\n4\n5\n6")), now);
    insta::assert_snapshot!(screen(&mut t, 60, 14));
}

#[test]
fn view_user_box_carries_the_prompt_glyph() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(&ev_user("first line\nsecond line"), now);
    insta::assert_snapshot!(screen(&mut t, 40, 5));
}

// --- Node's index.test.ts, the rendering cases -------------------------------------------------------------------

// Port of index.test.ts: "the call header is a glyph, the bold name, then every argument as key=value". A bash call is
// a box with the header in its top border, and the header is `$ command` (the timeout is not in it).
#[test]
fn the_call_header_is_a_glyph_the_name_and_the_command_in_the_box() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(
        &start("b", "bash", json!({ "command": "npm test", "timeout": 30 })),
        now,
    );
    t.push(&end("b", "bash", ToolOutput::text("")), now);
    let top = shown(&mut t, 80, 6)[0].clone();
    assert!(
        top.starts_with(" ╭─ • bash  $ npm test ") && top.ends_with("─╮"),
        "{top:?}"
    );
    assert!(!top.contains("timeout"), "{top:?}");
    // A one-line tool (grep) is the plain header.
    let mut g = Transcript::new();
    g.push(&start("g", "grep", json!({ "pattern": "x" })), now);
    g.push(&end("g", "grep", ToolOutput::text("")), now);
    assert_eq!(shown(&mut g, 80, 4), [" • grep  \"x\""]);
}

// A change of icon set lays out the calls already shown again: a finished call's mark changes with the set.
#[test]
fn a_mode_change_draws_a_finished_call_in_the_new_set() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(&start("b", "bash", json!({ "command": "x" })), now);
    t.push(&end("b", "bash", ToolOutput::text("done")), now);
    assert!(screen(&mut t, 40, 4).contains("• bash"));
    t.set_icon_mode(IconMode::Nerd);
    assert!(screen(&mut t, 40, 4).contains("● bash"));
}

// Port of index.test.ts: "the glyph takes its colour from the state: dim while running, green when done, red on
// error". The running glyph is the spinner in accent; the border takes the same state colour.
#[test]
fn the_glyph_and_the_border_take_the_state_colour() {
    let theme = Theme::default();
    let border = |buf: &Buffer| buf.content.iter().find(|cell| cell.symbol() == "╭").map(|cell| cell.fg);
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(&start("b", "bash", json!({ "command": "x" })), now);
    let buf = draw(&mut t, 40, 4);
    assert_eq!(
        glyph_color(&buf, "bash"),
        Some(theme.color(Token::Accent)),
        "running: spinner accent"
    );
    assert_eq!(border(&buf), Some(theme.color(Token::Accent)));
    t.push(&end("b", "bash", ToolOutput::text("done")), now);
    let buf = draw(&mut t, 40, 4);
    assert_eq!(
        glyph_color(&buf, "bash"),
        Some(theme.color(Token::Success)),
        "done: green"
    );
    assert_eq!(border(&buf), Some(theme.color(Token::Success)));
    let mut bad = Transcript::new();
    bad.push(&start("b", "bash", json!({ "command": "x" })), now);
    bad.push(&end("b", "bash", ToolOutput::error("boom")), now);
    assert_eq!(
        glyph_color(&draw(&mut bad, 40, 4), "bash"),
        Some(theme.color(Token::Error)),
        "failed: red"
    );
    assert_eq!(border(&draw(&mut bad, 40, 4)), Some(theme.color(Token::Error)));
    // A subagent's glyph is its indigo, and its header row takes the state colour of the arrow.
    let mut sub = Transcript::new();
    sub.push(&start("s", "subagent", json!({ "agent": "a", "task": "t" })), now);
    assert_eq!(shown(&mut sub, 40, 4)[0], " > a  t");
}

// Port of index.test.ts: "work: a one-line tool's result is dim, indented, first 2 + last 2 lines; a read shows nothing
// until ctrl+o".
#[test]
fn work_results_keep_two_head_and_two_tail_lines_and_a_read_shows_nothing() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(&start("g", "grep", json!({ "pattern": "x" })), now);
    t.push(&end("g", "grep", ToolOutput::text("a\nb\nc\nd\ne\nf\ng")), now);
    let lines = shown(&mut t, 80, 12);
    assert_eq!(
        lines[1..],
        [
            "   a",
            "   b",
            "   ┄ 3 lines hidden · ctrl+o to expand ┄",
            "   f",
            "   g"
        ]
    );
    let buf = draw(&mut t, 80, 12);
    let row = (0..buf.area.height)
        .find(|&y| text_row(&buf, y).contains("  a"))
        .unwrap_or(0);
    assert_eq!(buf[(3, row)].fg, Theme::default().color(Token::Dim), "results are dim");

    let mut r = Transcript::new();
    r.push(&start("r", "read", json!({ "path": "a.txt" })), now);
    r.push(&end("r", "read", ToolOutput::text("a\nb")), now);
    assert_eq!(shown(&mut r, 80, 6), [" • read  a.txt"]);
    r.set_tools_expanded(true);
    assert_eq!(shown(&mut r, 80, 6), [" • read  a.txt", "   a", "   b"]);
}

// Port of index.test.ts: "full: a 5000-line bash result is a card with its first and last lines and the hidden count"
// (work mode: two lines at each end, not eight).
#[test]
fn a_5000_line_bash_result_is_a_card_with_head_tail_and_the_hidden_count() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(&start("b", "bash", json!({ "command": "seq 5000" })), now);
    let output = numbered_lines(5000);
    t.push(&end("b", "bash", ToolOutput::text(output)), now);
    let out = shown(&mut t, 60, 12);
    assert_eq!(out.len(), 1 + 2 + 1 + 2 + 1, "{out:#?}");
    assert!(out[1].starts_with(" │ row 1 ") && out[2].starts_with(" │ row 2 "));
    assert!(out[3].contains("4996 lines hidden"), "{}", out[3]);
    assert!(out[4].starts_with(" │ row 4999") && out[5].starts_with(" │ row 5000 "));
    assert!(out[6].starts_with(" ╰─") && out[6].ends_with("─╯"));
}

// Port of index.test.ts: "a long task argument is wrapped in full at 60, 80 and 120 columns when expanded (ctrl+o)".
#[test]
fn a_long_task_is_wrapped_in_full_at_60_80_and_120_columns_when_expanded() {
    let task = (0..30).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ");
    for width in [60u16, 80, 120] {
        let mut t = Transcript::new();
        t.set_tools_expanded(true);
        t.push(
            &start("s", "subagent", json!({ "name": "gravity_e", "task": task })),
            Instant::now(),
        );
        let lines = shown(&mut t, width, 30);
        assert!(lines.len() >= 2, "{width} columns wraps: {lines:?}");
        for line in &lines {
            assert!(line.chars().count() <= usize::from(width), "{width}: {line:?}");
        }
        let squash = |s: &str| s.split_whitespace().collect::<String>();
        assert!(
            squash(&lines.join("")).contains(&squash(&task)),
            "{width} columns keeps the whole task"
        );
    }
}

// Port of index.test.ts: "an MCP or unknown tool gets the same header, with its arguments in full". Collapsed, the
// header is one line; expanded, every argument shows whole.
#[test]
fn an_mcp_or_unknown_tool_header_is_one_line_and_expands_to_every_argument() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(&start("m", "mcp__files__list", json!({ "query": "notes" })), now);
    t.push(&end("m", "mcp__files__list", ToolOutput::text("")), now);
    assert_eq!(shown(&mut t, 80, 4), [r#" • mcp__files__list query="notes""#]);

    let long = "x".repeat(400);
    let mut u = Transcript::new();
    u.push(&start("m", "mcp__files__list", json!({ "task": long })), now);
    u.push(&end("m", "mcp__files__list", ToolOutput::text("")), now);
    let collapsed = shown(&mut u, 80, 4);
    assert_eq!(collapsed.len(), 1);
    assert!(
        collapsed[0].ends_with('…') && collapsed[0].chars().count() <= 80,
        "{:?}",
        collapsed[0]
    );
    u.set_tools_expanded(true);
    assert!(shown(&mut u, 500, 4).iter().any(|l| l.contains(&long)));
}

// Port of index.test.ts: "an image read is only its header in work, and a blank line after".
#[test]
fn an_image_read_is_only_its_header() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(&start("r", "read", json!({ "path": "pic.png" })), now);
    t.push(
        &end(
            "r",
            "read",
            ToolOutput {
                content: vec![ContentBlock::image("x", "image/png")],
                details: None,
                is_error: false,
            },
        ),
        now,
    );
    assert_eq!(shown(&mut t, 60, 4), [" • read  pic.png"]);
}

// Port of index.test.ts: "thinking: hidden in quiet; work and full keep the markdown for ctrl+t; the one-line hook hides
// only in quiet". Work shows the thinking as its text when ctrl+t opens it, and the one line when it is hidden.
#[test]
fn thinking_is_the_one_line_when_hidden_and_the_text_when_shown() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(
        &assistant_end(
            vec![thinking("the plan"), ContentBlock::text("ok")],
            StopReason::Stop,
            None,
        ),
        now,
    );
    assert!(screen(&mut t, 60, 6).contains("the plan"));
    t.set_show_thinking(false);
    let hidden = shown(&mut t, 60, 6);
    assert_eq!(hidden[0], " · thought · the plan · ctrl+t", "{hidden:?}");
}

// A running card's live state is its bottom border, from one second on: a timed bash call shows the budget's bar and the
// time against the timeout, an untimed one its time, and a write its time and the expand hint (no esc: it is not
// interrupted from the card).
#[test]
fn a_running_bash_card_shows_its_budget_bar_and_time_on_its_bottom_border() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(
        &start("b", "bash", json!({ "command": "sleep 540", "timeout": 580 })),
        now,
    );
    t.tick(now + Duration::from_millis(500));
    let early = shown(&mut t, 90, 6).last().cloned().unwrap_or_default();
    assert!(early.starts_with(" ╰"), "{early:?}");
    assert!(
        !early.contains('━') && !early.contains("esc"),
        "no live state yet: {early:?}"
    );
    t.tick(now + Duration::from_secs(12));
    let out = shown(&mut t, 90, 6);
    assert_eq!(
        out.last().map(String::as_str),
        Some(&*format!(
            " ╰─ ━───────── 12s / 9m40s · esc to interrupt · ctrl+o to expand {}╯",
            "─".repeat(24)
        )),
        "{out:?}"
    );
}

// One esc press arms the stop of the run, and the running card then says `esc again to stop` until the stop is
// disarmed; the card's lines are laid out again for each change.
#[test]
fn a_running_card_says_esc_again_to_stop_while_the_stop_is_armed() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(&start("u", "bash", json!({ "command": "cargo test" })), now);
    t.push(&partial("u", "bash", "compiling a"), now);
    t.tick(now + Duration::from_secs(12));
    let last = |t: &mut Transcript| shown(t, 90, 6).last().cloned().unwrap_or_default();
    assert!(last(&mut t).contains("· esc to interrupt ·"), "{:?}", last(&mut t));
    t.set_stop_armed(true);
    assert!(last(&mut t).contains("· esc again to stop ·"), "{:?}", last(&mut t));
    assert!(!last(&mut t).contains("to interrupt"), "{:?}", last(&mut t));
    t.set_stop_armed(false);
    assert!(last(&mut t).contains("· esc to interrupt ·"), "{:?}", last(&mut t));
}

// A running card is a closed box at 80 and 40 columns: the live state fits the bottom border (narrow, the expand hint
// goes first, then the budget's text), and the box keeps its bottom border when the result is in, so the card's height
// changes by the result rows only.
#[test]
fn a_running_card_is_a_closed_box_with_its_live_state_at_80_and_40_columns() {
    let now = Instant::now();
    let mut timed = Transcript::new();
    timed.push(
        &start("t", "bash", json!({ "command": "cargo test", "timeout": 120 })),
        now,
    );
    timed.push(&partial("t", "bash", "compiling a\ncompiling b"), now);
    timed.tick(now + Duration::from_secs(12));
    insta::assert_snapshot!("tool_card_bash_timed_running_80", screen(&mut timed, 80, 8));
    insta::assert_snapshot!("tool_card_bash_timed_running_40", screen(&mut timed, 40, 8));
    let narrow = shown(&mut timed, 40, 8);
    assert!(
        narrow
            .last()
            .is_some_and(|l| l.starts_with(" ╰─ ━───────── 12s · esc to interrupt")),
        "{narrow:?}"
    );

    let mut untimed = Transcript::new();
    untimed.push(&start("u", "bash", json!({ "command": "cargo test" })), now);
    untimed.push(&partial("u", "bash", "compiling a\ncompiling b"), now);
    untimed.tick(now + Duration::from_secs(12));
    insta::assert_snapshot!("tool_card_bash_running_80", screen(&mut untimed, 80, 8));
    insta::assert_snapshot!("tool_card_bash_running_40", screen(&mut untimed, 40, 8));
    let narrow = shown(&mut untimed, 40, 8);
    assert!(
        narrow
            .last()
            .is_some_and(|l| l.starts_with(" ╰─ running 12s · esc to interrupt")),
        "{narrow:?}"
    );

    let mut write = Transcript::new();
    write.push(
        &start("w", "write", json!({ "path": "notes.txt", "content": "hello" })),
        now,
    );
    write.tick(now + Duration::from_secs(12));
    insta::assert_snapshot!("tool_card_write_running_80", screen(&mut write, 80, 8));
    insta::assert_snapshot!("tool_card_write_running_40", screen(&mut write, 40, 8));
    let narrow = shown(&mut write, 40, 8);
    assert!(
        narrow
            .last()
            .is_some_and(|l| l.starts_with(" ╰─ running 12s · ctrl+o to expand ")),
        "{narrow:?}"
    );

    timed.push(&end("t", "bash", ToolOutput::text("ok")), now + Duration::from_secs(13));
    insta::assert_snapshot!("tool_card_bash_done_80", screen(&mut timed, 80, 8));
    insta::assert_snapshot!("tool_card_bash_done_40", screen(&mut timed, 40, 8));
    let done = shown(&mut timed, 40, 8);
    assert!(
        done.last()
            .is_some_and(|l| l.starts_with(" ╰─") && !l.contains('━') && !l.contains("running")),
        "{done:?}"
    );
}

// Port of rows.test.ts "finished: duration from 1s, interrupted in yellow, timed out in red": the duration shows from one
// second, and a timeout names itself.
#[test]
fn a_finished_call_shows_its_duration_and_how_it_ended() {
    let now = Instant::now();
    let mut t = Transcript::new();
    t.push(&start("b", "bash", json!({ "command": "go test" })), now);
    t.push(
        &AgentEvent::ToolExecutionEnd {
            tool_call_id: "b".into(),
            tool_name: "bash".into(),
            result: ToolOutput::text("ok"),
            duration_ms: Some(4400),
        },
        now,
    );
    assert!(
        shown(&mut t, 80, 4)[0].contains("$ go test  4.4s"),
        "{:?}",
        shown(&mut t, 80, 4)
    );
    let mut slow = Transcript::new();
    slow.push(&start("b", "bash", json!({ "command": "x" })), now);
    slow.push(
        &AgentEvent::ToolExecutionEnd {
            tool_call_id: "b".into(),
            tool_name: "bash".into(),
            result: ToolOutput::error("Command timed out after 30 seconds"),
            duration_ms: Some(180_000),
        },
        now,
    );
    let buf = draw(&mut slow, 80, 4);
    assert!(text(&buf).contains("timed out after 3m00s"), "{}", text(&buf));
    assert_eq!(glyph_color(&buf, "bash"), Some(Theme::default().color(Token::Error)));
}

// --- The bound on a collapsed call --------------------------------------------------------------------------------

/// Node's collapsed subagent call (index.ts:271 paints `[BLANK_ROW, ...subagentCallRows(...)]`, and subagent-row.ts:134
/// gives the header, one row per task and the state row): 1 + 1 + 1 rows for one task. Rust gives the same rows.
const NODE_SUBAGENT_COLLAPSED_ROWS: u16 = 3;

// The hard rule: no tool call takes more than a few lines collapsed. A subagent call with a 3000-character task is no
// taller than Node's collapsed call (3 rows, the blank line before it included), at narrow and wide terminals alike.
#[test]
fn a_subagent_call_with_a_3000_character_task_is_no_taller_than_nodes_collapsed_call() {
    let task = "Investigate the scheduler regression and report back. ".repeat(60);
    assert!(task.len() >= 3000);
    for width in [80u16, 200] {
        let mut t = Transcript::new();
        t.push(
            &start("s", "subagent", json!({ "agent": "scout", "task": task })),
            Instant::now(),
        );
        assert!(
            t.height(width) <= NODE_SUBAGENT_COLLAPSED_ROWS,
            "{width} columns: {} rows",
            t.height(width)
        );
        // The header is one line, the state row the other.
        assert_eq!(shown(&mut t, width, 6).len(), 2, "{width} columns");
    }
}

// The same bound for a bash call: a 3000-character command and 5000 lines of output take the box of Node's work view
// (the blank line, the header, two lines, the hidden count, two lines, the bottom): 8 rows.
const NODE_BASH_COLLAPSED_ROWS: u16 = 8;

#[test]
fn a_bash_call_with_a_long_command_and_output_is_no_taller_than_nodes_collapsed_box() {
    let command = format!("echo {}", "x".repeat(3000));
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(&start("b", "bash", json!({ "command": command })), now);
    let output = numbered_lines(5000);
    t.push(&end("b", "bash", ToolOutput::text(output)), now);
    assert!(t.height(80) <= NODE_BASH_COLLAPSED_ROWS, "{} rows", t.height(80));
}

/// A resumed or rewound conversation is shown as the settings say: with low motion its thinking line stands still.
#[test]
fn a_replaced_transcript_keeps_low_motion() {
    use spidair_tui::app::{App, UiRequest};
    use spidair_tui::panel::settings::PanelSettings;
    use spidair_types::AssistantEvent;
    let t0 = Instant::now();
    let mut app = App::new(Theme::default())
        .with_boot_animation(false)
        .with_panel_settings(PanelSettings::default().with_low_motion(true));
    app.handle_ui(UiRequest::ReplaceTranscript(Vec::new()), t0);
    for event in [
        AssistantEvent::ThinkingStart { content_index: 0 },
        AssistantEvent::ThinkingDelta {
            content_index: 0,
            delta: "Checking.".into(),
        },
    ] {
        app.handle_agent(
            &AgentEvent::MessageUpdate {
                assistant_message_event: event,
            },
            t0,
        );
    }
    let line = |app: &mut App, at: Instant| {
        app.tick(at);
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
        term.draw(|frame| app.draw(frame)).unwrap();
        let buf = term.backend().buffer();
        (0..20)
            .map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .find(|row| row.contains("thinking"))
            .expect("the thinking line")
    };
    let first = line(&mut app, t0 + Duration::from_millis(10));
    let later = line(&mut app, t0 + Duration::from_millis(310));
    assert_eq!(first, later);
}

/// A search left open over a rewind looks in the conversation that is there now.
#[test]
fn an_open_search_looks_in_the_replaced_transcript() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use spidair_tui::app::{App, UiRequest};
    let t0 = Instant::now();
    let mut app = App::new(Theme::default()).with_boot_animation(false);
    let press = |app: &mut App, code, mods| app.handle_terminal(Event::Key(KeyEvent::new(code, mods)), t0);
    press(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL);
    for c in "needle".chars() {
        press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
    }
    let found = AgentEvent::MessageEnd {
        message: Box::new(Message::User(UserMessage::new("a needle here"))),
    };
    app.handle_ui(UiRequest::ReplaceTranscript(vec![found]), t0);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
    term.draw(|frame| app.draw(frame)).unwrap();
    let buf = term.backend().buffer();
    let shown: String = buf.content.iter().map(ratatui::buffer::Cell::symbol).collect();
    assert!(shown.contains("1/1"), "{shown}");
}
