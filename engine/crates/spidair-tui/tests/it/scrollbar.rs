//! The transcript's scrollbar: one column at the right edge of the transcript, between it and the side panel, that
//! shows only while the conversation is taller than the screen, with a thumb where the scroll is.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{Event, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::app::{App, UiRequest};
use spidair_tui::panel::settings::PanelSettings;
use spidair_tui::transcript::Transcript;
use spidair_tui::{Component, Theme};
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message, StopReason, UserMessage};

/// The track's glyph, as the Files tab draws it.
const TRACK: char = '░';
/// The thumb's glyph.
const THUMB: char = '█';

fn draw(t: &mut Transcript, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    t.render(area, &mut buf, &Theme::default());
    buf
}

/// The symbols of the column at `x`, top to bottom.
fn column(buf: &Buffer, x: u16) -> Vec<char> {
    (0..buf.area.height)
        .map(|y| buf[(x, y)].symbol().chars().next().unwrap_or(' '))
        .collect()
}

/// One row as text, trailing blanks trimmed.
fn row(buf: &Buffer, y: u16) -> String {
    let text: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
    text.trim_end().to_owned()
}

/// The whole screen, with its blanks made visible for a failure message.
fn screen(buf: &Buffer) -> String {
    (0..buf.area.height).fold(String::new(), |mut out, y| {
        let _ = writeln!(out, "{}", row(buf, y).replace(' ', "·"));
        out
    })
}

fn failure(what: &str, buf: &Buffer) -> String {
    format!("{what}\n{}", screen(buf))
}

/// Whether the cell is the bar's: the track or the thumb.
fn is_bar(c: char) -> bool {
    c == TRACK || c == THUMB
}

fn prompt(t: &mut Transcript, now: Instant, text: &str) {
    t.push(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::User(UserMessage::new(text))),
        },
        now,
    );
}

fn answer(t: &mut Transcript, now: Instant, text: &str) {
    t.push(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::text(text)],
                stop_reason: StopReason::Stop,
                ..AssistantMessage::default()
            })),
        },
        now,
    );
}

/// A conversation of `turns` question-answer pairs, one line each.
fn conversation(turns: usize) -> Transcript {
    let now = Instant::now();
    let mut t = Transcript::new();
    for i in 0..turns {
        prompt(&mut t, now, &format!("question {i}"));
        answer(&mut t, now, &format!("answer {i}"));
    }
    t
}

#[test]
fn a_long_conversation_shows_the_bar_at_the_right_edge() {
    let (width, height) = (40, 12);
    let mut t = conversation(40);
    let buf = draw(&mut t, width, height);
    let bar = column(&buf, width - 1);
    assert!(
        bar.iter().all(|c| is_bar(*c)),
        "{}",
        failure("the last column is the bar's", &buf)
    );
    // At the tail the thumb sits against the bottom of the track, and the track runs above it.
    assert_eq!(
        bar.last(),
        Some(&THUMB),
        "{}",
        failure("the thumb ends at the bottom", &buf)
    );
    assert!(
        bar.contains(&TRACK),
        "{}",
        failure("the track shows above the thumb", &buf)
    );
    // Every cell of the column is one glyph of the bar: no text is drawn over it.
    assert!(
        (0..height).all(|y| buf[(width - 1, y)].symbol().chars().count() == 1),
        "{}",
        failure("one glyph per cell", &buf)
    );
}

#[test]
fn a_short_conversation_shows_no_bar() {
    let mut t = conversation(1);
    let buf = draw(&mut t, 40, 12);
    assert!(
        column(&buf, 39).iter().all(|c| *c == ' '),
        "{}",
        failure("nothing is drawn in the bar's column", &buf)
    );
    assert!(!screen(&buf).contains(THUMB), "{}", failure("no thumb", &buf));
}

#[test]
fn the_bar_switches_on_when_the_screen_just_fills_up() {
    // A conversation of exactly `rows` rows fills the screen with no bar; one row less turns it on, and a taller
    // screen turns it off again (the width is remembered between frames, so both flips have to be exercised).
    let mut t = conversation(2);
    let rows = t.height(40);
    let full = draw(&mut t, 40, rows);
    assert!(
        column(&full, 39).iter().all(|c| !is_bar(*c)),
        "{}",
        failure("a screen the conversation fills exactly has no bar", &full)
    );
    let short = draw(&mut t, 40, rows - 1);
    assert!(
        column(&short, 39).iter().all(|c| is_bar(*c)),
        "{}",
        failure("one row less and the bar is on", &short)
    );
    let full = draw(&mut t, 40, rows);
    assert!(
        column(&full, 39).iter().all(|c| !is_bar(*c)),
        "{}",
        failure("a taller screen takes the bar away again", &full)
    );
}

#[test]
fn the_bar_takes_no_column_from_the_text() {
    // One paragraph of one unbroken word: it wraps at the text's width, so the rows measure that width.
    let word = "x".repeat(200);
    let mut wide = Transcript::new();
    prompt(&mut wide, Instant::now(), &word);
    let whole = draw(&mut wide, 40, 40);
    let mut beside = Transcript::new();
    prompt(&mut beside, Instant::now(), &word);
    let bar = draw(&mut beside, 40, 6);
    assert!(
        column(&whole, 39).iter().all(|c| !is_bar(*c)),
        "{}",
        failure("a conversation that fits has no bar", &whole)
    );
    assert!(
        column(&bar, 39).iter().all(|c| is_bar(*c)),
        "{}",
        failure("a conversation taller than the screen has the bar", &bar)
    );
    // The bar's column is taken out of the text's width: the text wraps one column narrower, no glyph under the bar.
    let wrapped = |buf: &Buffer, columns: u16| -> usize {
        (0..buf.area.height)
            .filter(|&y| !row(buf, y).is_empty())
            .map(|y| (0..columns).filter(|&x| buf[(x, y)].symbol() == "x").count())
            .max()
            .unwrap_or(0)
    };
    assert_eq!(
        wrapped(&bar, 39) + 1,
        wrapped(&whole, 40),
        "the bar costs the text one column"
    );
    // And nothing is clipped: the text beside the bar is laid out exactly as on a screen one column narrower.
    let mut narrow = Transcript::new();
    prompt(&mut narrow, Instant::now(), &word);
    let narrow = draw(&mut narrow, 39, 40);
    let rows_of = |buf: &Buffer, columns: u16| -> Vec<String> {
        (0..buf.area.height)
            .map(|y| {
                let text: String = (0..columns).map(|x| buf[(x, y)].symbol()).collect();
                text.trim_end().to_owned()
            })
            .filter(|r| !r.is_empty())
            .collect()
    };
    let (long, short) = (rows_of(&narrow, 39), rows_of(&bar, 39));
    assert!(
        long.ends_with(&short),
        "the rows beside the bar are a suffix of the same text at 39 columns"
    );
    assert_eq!(short.len(), 5, "five rows of the paragraph are on the short screen");
}

#[test]
fn the_bar_follows_the_scroll() {
    let (width, height) = (40, 12);
    let mut t = conversation(12);
    let tail = draw(&mut t, width, height);
    let bottom = column(&tail, width - 1);
    assert_eq!(bottom.last(), Some(&THUMB), "{}", failure("at the bottom", &tail));
    assert_ne!(bottom.first(), Some(&THUMB), "{}", failure("not at the top", &tail));
    // Up to the oldest line: the thumb climbs to the first cell.
    for _ in 0..12 {
        t.page_up();
    }
    let up = draw(&mut t, width, height);
    let top = column(&up, width - 1);
    assert_eq!(
        top.first(),
        Some(&THUMB),
        "{}",
        failure("scrolled up: the thumb is at the top", &up)
    );
    assert_ne!(
        top.last(),
        Some(&THUMB),
        "{}",
        failure("and no longer at the bottom", &up)
    );
    // Part way back down it sits inside the track, neither end touched.
    t.scroll_by(i32::from(height) * 2);
    let mid = draw(&mut t, width, height);
    let inside = column(&mid, width - 1);
    assert!(
        inside.first().is_some_and(|c| *c == TRACK),
        "{}",
        failure("track above", &mid)
    );
    assert!(
        inside.last().is_some_and(|c| *c == TRACK),
        "{}",
        failure("track below", &mid)
    );
    assert!(
        inside.contains(&THUMB),
        "{}",
        failure("the thumb is in the middle", &mid)
    );
    // Ctrl+End puts it back where it started.
    t.scroll_to_bottom();
    let back = draw(&mut t, width, height);
    assert_eq!(
        column(&back, width - 1),
        bottom,
        "{}",
        failure("ctrl+end puts the thumb back", &back)
    );
}

#[test]
fn the_bar_follows_content_that_grows_at_the_bottom() {
    let (width, height) = (40, 12);
    // Short enough that the thumb is several cells long, so it has room to shrink.
    let mut t = conversation(8);
    let before = column(&draw(&mut t, width, height), width - 1);
    let now = Instant::now();
    for i in 0..10 {
        answer(&mut t, now, &format!("more {i}"));
        let buf = draw(&mut t, width, height);
        let bar = column(&buf, width - 1);
        assert_eq!(
            bar.last(),
            Some(&THUMB),
            "{}",
            failure("the thumb stays at the bottom", &buf)
        );
        assert!(bar.contains(&TRACK), "{}", failure("over a track", &buf));
        if i == 9 {
            assert!(
                (0..height).any(|y| row(&buf, y).contains("more 9")),
                "{}",
                failure("the newest line is shown", &buf)
            );
        }
    }
    // The thumb is a window over more rows than before, so it is shorter than the tail's was.
    let after = column(&draw(&mut t, width, height), width - 1);
    let size = |bar: &[char]| bar.iter().filter(|c| **c == THUMB).count();
    assert!(size(&after) < size(&before), "the thumb shrinks as the history grows");
}

/// An app on a 100-wide screen holding a conversation long enough to overflow its transcript.
fn long_app(now: Instant) -> App {
    let mut app = App::new(Theme::default()).with_panel_settings(PanelSettings::default().with_low_motion(true));
    for i in 0..20 {
        for message in [
            Message::User(UserMessage::new(format!("question {i}"))),
            Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::text(format!("answer {i}"))],
                stop_reason: StopReason::Stop,
                ..AssistantMessage::default()
            }),
        ] {
            app.handle_agent(
                &AgentEvent::MessageEnd {
                    message: Box::new(message),
                },
                now,
            );
        }
    }
    // A run in the side panel, so the column beside the transcript is on screen.
    app.handle_ui(
        UiRequest::SetRuns(vec![RunNode {
            pid: None,
            id: "runner-zz".into(),
            parent: None,
            agent: "runner".into(),
            model: None,
            thinking: None,
            task: "map the crate".into(),
            status: RunStatus::Running,
            depth: 0,
            cwd: PathBuf::from("/w"),
            worktree: None,
            output: PathBuf::from("/w/out.md"),
            started_ms: 1_700_000_000_000,
            ended_ms: None,
            turns: 2,
            tool_calls: 4,
            tokens: 3_400,
            cache_read: 0,
            cost_usd: 0.0,
            subtree_tokens: 0,
            subtree_cost_usd: 0.0,
            allocation: None,
            activity: "reading src/lib.rs".into(),
            question: None,
            children: vec![],
        }]),
        now,
    );
    app
}

/// The app's screen drawn on a `width` x `height` test terminal.
fn app_screen(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

/// The bar's cells in column `x`, top to bottom: the transcript's rows, which start at the top of the screen.
fn bar(buf: &Buffer, x: u16) -> Vec<char> {
    column(buf, x).into_iter().take_while(|c| is_bar(*c)).collect()
}

fn wheel(app: &mut App, up: bool, column: u16, row: u16, now: Instant) {
    let kind = if up {
        MouseEventKind::ScrollUp
    } else {
        MouseEventKind::ScrollDown
    };
    app.handle_terminal(
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }),
        now,
    );
}

#[test]
fn the_bar_stands_between_the_transcript_and_the_side_panel() {
    let now = Instant::now();
    let (width, height) = (100, 24);
    let mut app = long_app(now);
    let buf = app_screen(&mut app, width, height);
    // The panel takes the last 29 of the 100 columns at the default width: its divider is columns 71 and 72, and the bar
    // is the transcript's last one.
    let divider = 71;
    // The panel's border marks the rows the side column is on screen; the bar is the cell beside it on every one.
    let panel_rows: Vec<u16> = (0..height).filter(|&y| buf[(divider, y)].symbol() == "┃").collect();
    assert!(
        panel_rows.len() > 10,
        "{}",
        failure("the side panel is on screen", &buf)
    );
    for y in panel_rows {
        assert!(
            is_bar(buf[(divider - 1, y)].symbol().chars().next().unwrap_or(' ')),
            "{}",
            failure("the bar is the column left of the panel's border", &buf)
        );
    }
    assert!(
        column(&buf, divider).iter().all(|c| *c != TRACK && *c != THUMB),
        "{}",
        failure("the panel's border is not the bar's", &buf)
    );
    // The wheel over that column scrolls the transcript: the column belongs to it, not to the panel.
    let before = app_screen(&mut app, width, height);
    let tail = bar(&before, divider - 1);
    assert_eq!(tail.last(), Some(&THUMB), "{}", failure("at the bottom", &before));
    for _ in 0..3 {
        wheel(&mut app, true, divider - 1, 8, now);
    }
    let after = app_screen(&mut app, width, height);
    let scrolled = bar(&after, divider - 1);
    assert_ne!(
        scrolled,
        tail,
        "{}",
        failure("the wheel over the bar scrolls the transcript", &after)
    );
    assert!(screen(&after) != screen(&before), "the transcript moved");
    // And the wheel back down brings the tail back.
    for _ in 0..8 {
        wheel(&mut app, false, divider - 1, 8, now);
    }
    let back = app_screen(&mut app, width, height);
    assert_eq!(
        bar(&back, divider - 1),
        tail,
        "{}",
        failure("scrolling down returns to the tail", &back)
    );
}

fn button(app: &mut App, kind: MouseEventKind, column: u16, row: u16, now: Instant) {
    app.handle_terminal(
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }),
        now,
    );
}

/// With the side column open the bar is one cell left of the divider, and it is a control: pressing the thumb and
/// dragging it to the top shows the start of the conversation, dragging it back to the bottom follows the tail
/// again, and neither the side column's width nor a text selection is touched on the way (a press there used to start
/// a selection, and a near miss on the divider resized the column).
#[test]
fn the_bar_drags_the_transcript_with_the_side_column_open() {
    use crossterm::event::MouseButton;
    let now = Instant::now();
    let (width, height) = (100, 24);
    let mut app = long_app(now);
    let before = app_screen(&mut app, width, height);
    let divider = 71;
    let x = divider - 1;
    let tail = bar(&before, x);
    let thumb_row = u16::try_from(tail.iter().rposition(|c| *c == THUMB).expect("a thumb")).unwrap();
    let side_width = app.side().width(width, 60);
    button(&mut app, MouseEventKind::Down(MouseButton::Left), x, thumb_row, now);
    button(&mut app, MouseEventKind::Drag(MouseButton::Left), x, 0, now);
    button(&mut app, MouseEventKind::Up(MouseButton::Left), x, 0, now);
    let top = app_screen(&mut app, width, height);
    assert!(
        screen(&top).contains("question·0"),
        "{}",
        failure("the thumb at the top shows the start", &top)
    );
    assert_eq!(
        bar(&top, x).first(),
        Some(&THUMB),
        "{}",
        failure("the thumb is at the top", &top)
    );
    assert_eq!(
        app.side().width(width, 60),
        side_width,
        "the side column kept its width"
    );
    // And back down: the last cell is the bottom, where the transcript follows new output again.
    let thumb_row = u16::try_from(bar(&top, x).iter().position(|c| *c == THUMB).expect("a thumb")).unwrap();
    button(&mut app, MouseEventKind::Down(MouseButton::Left), x, thumb_row, now);
    button(&mut app, MouseEventKind::Drag(MouseButton::Left), x, height - 1, now);
    button(&mut app, MouseEventKind::Up(MouseButton::Left), x, height - 1, now);
    let back = app_screen(&mut app, width, height);
    assert_eq!(bar(&back, x), tail, "{}", failure("dragged back to the tail", &back));
}

/// The side column's first column on a `width`-column screen, as the app drew it (`App::draw` passes the panel's own
/// ceiling of 60 percent of the body).
fn column_x(app: &App, width: u16) -> u16 {
    width - app.side().width(width, 60)
}

/// The body rows of a column, top to bottom (the transcript's rows: they start at the screen's first row).
fn body_column(buf: &Buffer, x: u16) -> Vec<char> {
    column(buf, x).into_iter().take_while(|c| is_bar(*c)).collect()
}

/// Alt+`c`, a side panel key.
fn alt(app: &mut App, c: char, now: Instant) {
    app.handle_terminal(
        Event::Key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char(c),
            KeyModifiers::ALT,
        )),
        now,
    );
}

/// The bar's column is the transcript's last one at this size and state: the thumb is drawn over a track, nothing is
/// drawn under the bar, the bar stays out of the side column, and the wheel over it scrolls the transcript (and back).
fn assert_the_bar_holds_the_edge(app: &mut App, width: u16, height: u16, collapsed: bool, now: Instant) {
    let what = |text: &str| format!("{text} ({width} columns, collapsed {collapsed})");
    let buf = app_screen(app, width, height);
    // The side column's first column (its divider; the rail's when collapsed), by the width the app drew.
    let side_x = column_x(app, width);
    assert!(
        side_x < width && side_x > 0,
        "the column is on screen ({width} columns, collapsed {collapsed}): {side_x}"
    );
    // The bar is the transcript's last column, the one beside the column's divider: not the body's right edge, which
    // the column covers.
    let bar_x = side_x - 1;
    let bar = body_column(&buf, bar_x);
    assert!(
        bar.len() > 10,
        "{}",
        failure(&what("the bar runs down the transcript"), &buf)
    );
    // The thumb is drawn, against the bottom of the track (the app is at the tail), over a track above it.
    assert_eq!(
        bar.last(),
        Some(&THUMB),
        "{}",
        failure(&what("the thumb ends at the bottom"), &buf)
    );
    assert!(
        bar.contains(&TRACK),
        "{}",
        failure(&what("the track shows above the thumb"), &buf)
    );
    // Nothing is drawn under the bar: every cell of the transcript's rows in that column is the bar's.
    assert!(
        bar.iter().all(|c| is_bar(*c)),
        "{}",
        failure(&what("one glyph of the bar per row"), &buf)
    );
    // And the bar stays out of the side column's cells: the column's own first column is its divider.
    for y in 0..bar.len() {
        assert_eq!(
            buf[(side_x, u16::try_from(y).unwrap_or(0))].symbol(),
            "┃",
            "{}",
            failure(&what(&format!("row {y} of the column is its divider")), &buf)
        );
    }
    // The wheel over the bar column scrolls the transcript: the column is the transcript's, not the panel's.
    for _ in 0..3 {
        wheel(app, true, bar_x, 8, now);
    }
    let scrolled = app_screen(app, width, height);
    assert_ne!(
        body_column(&scrolled, bar_x),
        bar,
        "{}",
        failure(&what("the wheel over the bar scrolls"), &scrolled)
    );
    // And the wheel back down brings the tail back.
    for _ in 0..8 {
        wheel(app, false, bar_x, 8, now);
    }
    let back = app_screen(app, width, height);
    assert_eq!(
        body_column(&back, bar_x),
        bar,
        "{}",
        failure(&what("scrolling down returns to the tail"), &back)
    );
}

#[test]
fn the_bar_is_the_transcripts_last_column_with_the_side_column_open_or_collapsed() {
    let now = Instant::now();
    for width in [100u16, 120, 160] {
        for collapsed in [false, true] {
            let mut app = long_app(now);
            if collapsed {
                alt(&mut app, '\\', now);
            }
            assert_the_bar_holds_the_edge(&mut app, width, 24, collapsed, now);
        }
    }
}

#[test]
fn the_bar_follows_a_side_width_resize() {
    let now = Instant::now();
    let (width, height) = (120, 24);
    for wider in [true, false] {
        let mut app = long_app(now);
        let before = app_screen(&mut app, width, height);
        let old_bar = column_x(&app, width) - 1;
        assert_eq!(
            body_column(&before, old_bar).last(),
            Some(&THUMB),
            "{}",
            failure("the bar is at the column's edge before the resize", &before)
        );
        // Two steps wider (alt+> k), or one narrower, a frame after each as the loop draws.
        for _ in 0..(if wider { 2 } else { 1 }) {
            alt(&mut app, if wider { '>' } else { '<' }, now);
            app_screen(&mut app, width, height);
        }
        let after = app_screen(&mut app, width, height);
        let new_bar = column_x(&app, width) - 1;
        assert_ne!(new_bar, old_bar, "wider {wider}: the column moved");
        // The bar is the transcript's last column at the new width: drawn, with its thumb, and nothing under it.
        let bar = body_column(&after, new_bar);
        assert!(
            bar.len() > 10 && bar.iter().all(|c| is_bar(*c)),
            "{}",
            failure(
                &format!("the bar runs down the new last column (wider {wider})"),
                &after
            )
        );
        assert_eq!(
            bar.last(),
            Some(&THUMB),
            "{}",
            failure(&format!("the thumb is drawn at the new bottom (wider {wider})"), &after)
        );
        // No second bar is left where the transcript's edge used to be.
        assert!(
            !(0..height).any(|y| is_bar(after[(old_bar, y)].symbol().chars().next().unwrap_or(' '))),
            "{}",
            failure(
                &format!("the old edge is not the bar's any more (wider {wider})"),
                &after
            )
        );
        // And the wheel over the new bar column still scrolls the transcript.
        for _ in 0..3 {
            wheel(&mut app, true, new_bar, 8, now);
        }
        let scrolled = app_screen(&mut app, width, height);
        assert_ne!(
            body_column(&scrolled, new_bar),
            bar,
            "{}",
            failure(
                &format!("the wheel over the new bar scrolls (wider {wider})"),
                &scrolled
            )
        );
    }
}
