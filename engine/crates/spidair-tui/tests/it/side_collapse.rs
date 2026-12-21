//! The side panel's collapse in the app: the header button, the icon rail with its badges, Alt+\ from every context
//! (prompt, panel focused, browser view focused), the clicks on the rail, the sticky collapsed state with an incoming
//! diagram, narrow screens, the saved layout and the rebound key. Snapshots are of the side column's region only.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use std::cell::RefCell;
use std::io::Cursor;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};
use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use image::{ImageFormat, Rgb, RgbImage};
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::Theme;
use spidair_tui::app::{App, UiRequest};
use spidair_tui::keys::Keymap;
use spidair_tui::panel::browser::{Frame, ViewEvent};
use spidair_tui::panel::browser_feed::{BrowserFeed, FeedCommand};
use spidair_tui::panel::settings::PanelSettings;
use spidair_tui::panel::side::icons::{self as side_icons, ViewIcon};
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message};
use tokio::sync::mpsc::UnboundedReceiver;

const SIZES: [(u16, u16); 2] = [(120, 40), (200, 50)];

/// The terminal this suite draws the welcome for: truecolour, quadrant glyph set (the same fixed terminal the boot
/// scene's snapshots use). The app reads the terminal from its environment otherwise, and the test runner's own is not
/// a sextant terminal on every OS, so the welcome's spider would be another glyph set there.
fn welcome_env(key: &str) -> Option<String> {
    match key {
        "COLORTERM" => Some("truecolor".to_owned()),
        "SPIDAIR_GLYPHS" => Some("quadrant".to_owned()),
        _ => None,
    }
}

fn quiet() -> App {
    App::new(Theme::default())
        .with_panel_settings(PanelSettings::default().with_low_motion(true))
        .with_welcome_env(welcome_env)
}

fn run(id: &str, status: RunStatus) -> RunNode {
    RunNode {
        pid: None,
        id: id.into(),
        parent: None,
        agent: "runner".into(),
        model: None,
        thinking: None,
        task: "map the crate".into(),
        status,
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
    }
}

/// A quiet app with two running runs, so the side column is drawn.
fn with_runs() -> App {
    let mut app = quiet();
    let runs = vec![run("scout-1", RunStatus::Running), run("builder-2", RunStatus::Running)];
    app.handle_ui(UiRequest::SetRuns(runs), Instant::now());
    app
}

fn buffer(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

/// The screen rows from column `x0` on, trailing blanks trimmed.
fn region(buf: &Buffer, x0: u16) -> String {
    let area = buf.area;
    (0..area.height)
        .map(|y| {
            let row: String = (x0..area.width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The whole screen as rows.
fn screen(app: &mut App, width: u16, height: u16) -> String {
    region(&buffer(app, width, height), 0)
}

/// The first column of the side column on a `width`-column screen, as the app drew it.
fn column_x(app: &App, width: u16) -> u16 {
    width - app.side().width(width, 100)
}

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now());
}

fn alt(app: &mut App, c: char) {
    key(app, KeyCode::Char(c), KeyModifiers::ALT);
}

/// A conversation is open: the welcome screen's alt+1 to alt+3 are the side tabs' keys again (they resume sessions on
/// the welcome, see `welcome_tests`).
fn leave_welcome(app: &mut App) {
    app.handle_ui(a_message("hi"), Instant::now());
}

fn toggle(app: &mut App) {
    alt(app, '\\');
}

fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
    let event = MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_terminal(Event::Mouse(event), Instant::now());
}

fn click(app: &mut App, column: u16, row: u16) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), column, row);
    mouse(app, MouseEventKind::Up(MouseButton::Left), column, row);
}

/// A transcript with one plain message: any entry takes the welcome screen away.
fn a_message(text: &str) -> UiRequest {
    let msg = AssistantMessage {
        content: vec![ContentBlock::text(text)],
        ..AssistantMessage::default()
    };
    UiRequest::ReplaceTranscript(vec![AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(msg)),
    }])
}

/// A finished assistant message with a mermaid diagram no other test renders (`tag` makes the source unique).
fn diagram_transcript(tag: &str) -> UiRequest {
    let md = format!("```mermaid\nflowchart TD\n  A[Collapse probe {tag}] --> B[Drawn once]\n```\n");
    let msg = AssistantMessage {
        content: vec![ContentBlock::text(md)],
        ..AssistantMessage::default()
    };
    UiRequest::ReplaceTranscript(vec![AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(msg)),
    }])
}

/// The rail's icon `i` on a `w`-column screen: `(x, y)` cells. The expand button is the first item at the top, so
/// the icons start one row under it.
fn icon_at(app: &App, w: u16, i: u16) -> (u16, u16) {
    (column_x(app, w) + 1, i + 1)
}

/// The cell of the rail's `«` button: the row of the expand glyph in the rail's first cell column.
fn button_at(app: &mut App, w: u16, h: u16) -> (u16, u16) {
    let x = column_x(app, w) + 1;
    let buf = buffer(app, w, h);
    let glyph = side_icons::expand_glyph(IconMode::Unicode);
    let y = (0..h)
        .find(|&y| buf[(x, y)].symbol() == glyph)
        .expect("the expand button is on the rail");
    (x, y)
}

#[test]
fn expanded_header_shows_the_collapse_button() {
    for (w, h) in SIZES {
        let mut app = with_runs();
        let buf = buffer(&mut app, w, h);
        let rows = region(&buf, column_x(&app, w));
        let head: Vec<&str> = rows.lines().take(2).collect();
        assert_snapshot!(format!("expanded_header_{w}x{h}"), head.join("\n"));
    }
}

#[test]
fn collapsed_rail_shows_the_run_count_and_the_dot() {
    for (w, h) in SIZES {
        let mut app = with_runs();
        toggle(&mut app);
        // A diagram arrives while collapsed: the Diagrams icon gets a dot.
        app.handle_ui(diagram_transcript(&format!("rail{w}")), Instant::now());
        buffer(&mut app, w, h);
        app.tick(Instant::now());
        let buf = buffer(&mut app, w, h);
        assert!(app.side().collapsed());
        assert!(app.side().is_unseen("diagrams"), "the diagram reached the rail at {w}");
        assert_snapshot!(format!("rail_{w}x{h}"), region(&buf, column_x(&app, w)));
    }
}

#[test]
fn alt_backslash_toggles_from_the_prompt() {
    let mut app = with_runs();
    buffer(&mut app, 120, 40);
    toggle(&mut app);
    assert!(app.side().collapsed());
    let buf = buffer(&mut app, 120, 40);
    assert_eq!(120 - app.side().rail_width(), column_x(&app, 120));
    assert!(!region(&buf, 0).lines().next().unwrap_or("").contains("Agents"));
    toggle(&mut app);
    assert!(!app.side().collapsed());
}

/// Jobs is the seventh tab (the Browser tab is opt-in), and alt+8 is Board: no key of the tabs collapses the panel,
/// `alt+\` does.
#[test]
fn alt_seven_is_the_jobs_tab_and_alt_backslash_collapses() {
    let mut app = with_runs();
    buffer(&mut app, 120, 40);
    alt(&mut app, '7');
    assert_eq!(app.side().current_id(), Some("jobs"), "alt+7 selects the seventh tab");
    assert!(!app.side().collapsed(), "alt+7 does not collapse");
    alt(&mut app, '\\');
    assert!(app.side().collapsed(), "alt+\\ collapses");
}

#[test]
fn alt_backslash_toggles_with_the_panel_focused() {
    let mut app = with_runs();
    buffer(&mut app, 120, 40);
    alt(&mut app, '0');
    assert!(app.side().focused());
    toggle(&mut app);
    assert!(app.side().collapsed());
    assert!(!app.side().focused(), "collapsing takes the focus away");
    toggle(&mut app);
    assert!(!app.side().collapsed());
}

fn jpeg() -> Vec<u8> {
    let img = RgbImage::from_pixel(32, 32, Rgb([10, 200, 120]));
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, ImageFormat::Jpeg)
        .expect("encode test frame");
    out.into_inner()
}

struct Browser {
    app: App,
    commands: UnboundedReceiver<FeedCommand>,
    _events: Sender<ViewEvent>,
}

/// An app whose Browser tab is shown with a frame and the view focused (a click on the picture).
fn focused_browser() -> Browser {
    let (events, rx) = mpsc::channel();
    let (cmd_tx, commands) = tokio::sync::mpsc::unbounded_channel();
    let settings = PanelSettings::default().with_low_motion(true).with_browser_tab(true);
    let mut app = quiet()
        .with_panel_settings(settings)
        .with_browser_feed(BrowserFeed::from_channels(rx, cmd_tx));
    events
        .send(ViewEvent::Hello {
            protocol: 2,
            driving: true,
            tab_id: Some(7),
            reason: None,
        })
        .expect("feed open");
    events
        .send(ViewEvent::Frame(Frame {
            seq: 1,
            tab_id: 7,
            url: "https://example.test/".to_owned(),
            title: "T".to_owned(),
            ts: 1_001,
            width: 32,
            height: 32,
            css_width: None,
            css_height: None,
            jpeg: jpeg(),
        }))
        .expect("feed open");
    app.tick(Instant::now());
    buffer(&mut app, 120, 30);
    let x = column_x(&app, 120);
    click(&mut app, x + 1, 3);
    Browser {
        app,
        commands,
        _events: events,
    }
}

fn non_viewport(b: &mut Browser) -> Vec<FeedCommand> {
    let mut out = Vec::new();
    while let Ok(command) = b.commands.try_recv() {
        if !matches!(command, FeedCommand::Viewport { .. }) {
            out.push(command);
        }
    }
    out
}

#[test]
fn alt_backslash_with_the_browser_view_focused_collapses_and_is_not_forwarded() {
    let mut b = focused_browser();
    assert_eq!(b.app.side().current_id(), Some("browser"));
    non_viewport(&mut b);
    toggle(&mut b.app);
    assert!(b.app.side().collapsed());
    assert!(non_viewport(&mut b).is_empty(), "the page never sees the key");
    buffer(&mut b.app, 120, 30);
    assert!(
        !b.app
            .browser()
            .is_some_and(spidair_tui::panel::browser::BrowserView::shown)
            || b.app.side().shows_rail(),
        "the rail does not draw the stream"
    );
    toggle(&mut b.app);
    assert!(!b.app.side().collapsed());
    assert_eq!(b.app.side().current_id(), Some("browser"));
}

#[test]
fn alt_backslash_toggles_with_the_url_field_focused() {
    use spidair_tui::panel::browser::Focus;
    fn url_text(b: &Browser) -> String {
        match b.app.browser().expect("browser view").focus() {
            Focus::Url(line) => line.text(),
            other => panic!("not the URL line: {other:?}"),
        }
    }
    let mut b = focused_browser();
    non_viewport(&mut b);
    key(&mut b.app, KeyCode::F(6), KeyModifiers::NONE);
    key(&mut b.app, KeyCode::Char('x'), KeyModifiers::NONE);
    key(&mut b.app, KeyCode::Char('y'), KeyModifiers::NONE);
    let before = url_text(&b);
    assert!(before.ends_with("xy"), "the field has the typed text: {before}");
    non_viewport(&mut b);
    toggle(&mut b.app);
    assert!(b.app.side().collapsed());
    assert!(non_viewport(&mut b).is_empty(), "nothing was sent on the feed");
    assert_eq!(url_text(&b), before, "no backslash became text");
    toggle(&mut b.app);
    assert!(!b.app.side().collapsed());
    assert_eq!(url_text(&b), before);
}

/// Collapsed while the Browser tab was current, every rail icon still answers its click. The browser used to keep the
/// picture rectangle of its last frame and take the clicks inside it, which lies over the rail: only the icons above
/// the picture (the Agents one) worked until the column was expanded again.
#[test]
fn collapsed_on_the_browser_tab_every_rail_icon_answers() {
    let (width, height) = (120, 30);
    let tabs = {
        let mut b = focused_browser();
        toggle(&mut b.app);
        buffer(&mut b.app, width, height);
        b.app.side().view_ids().len()
    };
    for i in 0..u16::try_from(tabs).expect("a few tabs") {
        let mut b = focused_browser();
        assert_eq!(b.app.side().current_id(), Some("browser"));
        non_viewport(&mut b);
        toggle(&mut b.app);
        assert!(b.app.side().collapsed());
        buffer(&mut b.app, width, height);
        let want = b.app.side().view_ids()[usize::from(i)];
        let (x, y) = icon_at(&b.app, width, i);
        click(&mut b.app, x, y);
        assert!(!b.app.side().collapsed(), "icon {i} ({want}) expands the column");
        assert_eq!(b.app.side().current_id(), Some(want), "icon {i} opens its own tab");
        let sent = non_viewport(&mut b);
        assert!(sent.is_empty(), "icon {i}: the page got no click: {sent:?}");
    }
}

#[test]
fn header_button_collapses_and_rail_icon_expands_on_that_tab() {
    let (w, h) = (120, 40);
    let mut app = with_runs();
    buffer(&mut app, w, h);
    let button_x = w - 3;
    click(&mut app, button_x, 0);
    assert!(app.side().collapsed(), "the header button collapses");
    buffer(&mut app, w, h);
    let (x, y) = icon_at(&app, w, 2);
    click(&mut app, x, y);
    assert!(!app.side().collapsed());
    assert_eq!(app.side().current_id(), Some("files"));
}

#[test]
fn the_expand_button_is_the_rails_first_row_at_every_width_and_height() {
    let glyph = side_icons::expand_glyph(IconMode::Unicode);
    for w in [80u16, 100, 120, 160] {
        for h in [40u16, 9] {
            let mut app = with_runs();
            buffer(&mut app, w, h);
            // The rail on the Diagrams tab, so an expand on the current tab is visible in the tab it lands on.
            leave_welcome(&mut app);
            alt(&mut app, '2');
            assert_eq!(app.side().current_id(), Some("diagrams"));
            toggle(&mut app);
            assert!(app.side().collapsed());
            let buf = buffer(&mut app, w, h);
            let x = column_x(&app, w) + 1;
            // The button is the first item of the rail, above the first icon, and only there.
            assert_eq!(buf[(x, 0)].symbol(), glyph, "the glyph is on the top row at {w}x{h}");
            assert!(
                !(1..h).any(|y| buf[(x, y)].symbol() == glyph),
                "and nowhere else on the rail at {w}x{h}"
            );
            // A click on that row expands the column, on the tab it was on (no icon of its own).
            click(&mut app, x, 0);
            assert!(!app.side().collapsed(), "the top-row button expands at {w}x{h}");
            assert_eq!(app.side().current_id(), Some("diagrams"), "on its own tab at {w}x{h}");
        }
    }
}

#[test]
fn the_icons_keep_their_columns_under_the_expand_button() {
    let (w, h) = (120u16, 40);
    let mut app = with_runs();
    buffer(&mut app, w, h);
    toggle(&mut app);
    let buf = buffer(&mut app, w, h);
    let x = column_x(&app, w) + 1;
    // The strip's order, one row lower than it was: Agents first, Files third.
    assert_eq!(
        buf[(x, 1)].symbol(),
        side_icons::glyph(ViewIcon::Agents, IconMode::Unicode)
    );
    assert_eq!(
        buf[(x, 3)].symbol(),
        side_icons::glyph(ViewIcon::Files, IconMode::Unicode)
    );
    // A click on an icon row still opens the column on that icon's tab.
    let (icon_x, icon_y) = icon_at(&app, w, 2);
    click(&mut app, icon_x, icon_y);
    assert!(!app.side().collapsed());
    assert_eq!(app.side().current_id(), Some("files"), "the third icon is Files");
}

#[test]
fn rail_button_expands_on_the_last_tab() {
    let (w, h) = (120, 40);
    let mut app = with_runs();
    buffer(&mut app, w, h);
    leave_welcome(&mut app);
    alt(&mut app, '2');
    assert_eq!(app.side().current_id(), Some("diagrams"));
    toggle(&mut app);
    let (x, y) = button_at(&mut app, w, h);
    click(&mut app, x, y);
    assert!(!app.side().collapsed());
    assert_eq!(app.side().current_id(), Some("diagrams"));
}

#[test]
fn wheel_over_the_rail_changes_nothing() {
    let (w, h) = (120, 40);
    let mut app = with_runs();
    toggle(&mut app);
    buffer(&mut app, w, h);
    let before = screen(&mut app, w, h);
    let x = column_x(&app, w) + 1;
    for kind in [MouseEventKind::ScrollDown, MouseEventKind::ScrollUp] {
        mouse(&mut app, kind, x, 10);
    }
    assert!(app.side().collapsed());
    assert_eq!(app.side().current_id(), Some("agents"), "no tab step");
    assert_eq!(screen(&mut app, w, h), before, "no scroll anywhere");
}

#[test]
fn collapsed_is_sticky_with_an_incoming_diagram() {
    let (w, h) = (120, 40);
    let mut app = with_runs();
    toggle(&mut app);
    app.handle_ui(diagram_transcript("sticky"), Instant::now());
    buffer(&mut app, w, h);
    app.tick(Instant::now());
    buffer(&mut app, w, h);
    assert!(app.side().collapsed(), "a diagram does not open the panel");
    assert_eq!(app.side().current_id(), Some("agents"));
    assert!(
        app.side().is_unseen("diagrams"),
        "the rail's Diagrams icon gets the dot"
    );
    let (x, y) = icon_at(&app, w, 1);
    click(&mut app, x, y);
    assert!(!app.side().collapsed());
    assert_eq!(app.side().current_id(), Some("diagrams"));
    assert_eq!(app.diagrams().expect("diagrams").count(), 1);
    let screen = screen(&mut app, w, h);
    let header = screen.lines().next().unwrap_or("");
    assert!(
        header.contains("Diagra") || header.contains("100%"),
        "the Diagrams tab is drawn in the header: {header:?}"
    );
}

#[test]
fn alt_one_on_a_collapsed_panel_expands_it_on_view_one() {
    let mut app = with_runs();
    leave_welcome(&mut app);
    buffer(&mut app, 120, 40);
    alt(&mut app, '2');
    toggle(&mut app);
    buffer(&mut app, 120, 40);
    alt(&mut app, '1');
    assert!(!app.side().collapsed());
    assert_eq!(app.side().current_id(), Some("agents"));
}

#[test]
fn seventy_columns_show_the_rail_and_twenty_five_show_no_column() {
    let mut app = with_runs();
    let buf = buffer(&mut app, 70, 30);
    assert!(app.side().shows_rail());
    assert!(!app.side().collapsed(), "expanded is still chosen");
    assert_eq!(column_x(&app, 70), 70 - app.side().rail_width());
    assert_snapshot!("narrow_70", region(&buf, 70 - app.side().rail_width()));
    // The rail is a few columns: it draws down to a phone's width and stops below 30 columns.
    let at_thirty = screen(&mut app, 30, 30);
    assert!(
        at_thirty.contains('«'),
        "the rail's expand button at 30 columns: {at_thirty}"
    );
    let mut bare = quiet();
    let none = screen(&mut bare, 25, 30);
    assert_eq!(screen(&mut app, 25, 30), none, "below 30 columns nothing is drawn");
}

/// The column was asked for (`alt+1`, a click, `alt+\`): it stays on screen when the keys leave it, empty or not, and
/// only collapsing takes it away. An empty tab used to vanish on the next Esc, and `alt+\` twice could end with
/// nothing on screen while the notice said the panel was expanded.
#[test]
fn an_asked_for_column_stays_on_screen_when_the_keys_leave_it() {
    let (w, h) = (120, 40);
    let mut app = quiet();
    leave_welcome(&mut app);
    // Nothing to show yet: begin on the rail, as a session with no runs does.
    toggle(&mut app);
    assert!(app.side().collapsed());
    buffer(&mut app, w, h);
    let rail = region(&buffer(&mut app, w, h), column_x(&app, w));
    alt(&mut app, '1');
    assert!(
        !app.side().collapsed() && app.side().focused(),
        "alt+1 expands with the keys"
    );
    let asked = region(&buffer(&mut app, w, h), column_x(&app, w));
    assert!(asked.contains("Agents"), "alt+1 shows the column: {asked:?}");
    assert_ne!(asked, rail);
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.side().focused(), "Esc gave the keys back");
    assert!(app.side().asked(), "but the column was asked for");
    let after = region(&buffer(&mut app, w, h), column_x(&app, w));
    assert!(after.contains("Agents"), "Esc does not hide the column: {after:?}");
    // Collapsing is the one thing that unasks for it; the next expand asks again.
    toggle(&mut app);
    assert!(app.side().collapsed() && !app.side().asked());
    toggle(&mut app);
    assert!(app.side().asked());
}

/// A column that has never been drawn (nothing to show, nothing asked for) still answers the key that asks for it: with
/// no column on screen there is no width to check, and `alt+1` used to be dropped entirely.
#[test]
fn a_tab_key_opens_a_column_that_was_never_drawn() {
    let (w, h) = (120, 40);
    let mut app = quiet();
    leave_welcome(&mut app);
    let before = screen(&mut app, w, h);
    assert!(
        !before.contains("Agents"),
        "nothing to show, nothing asked for: no column\n{before}"
    );
    alt(&mut app, '1');
    assert!(app.side().asked(), "alt+1 asked for the column");
    assert_eq!(app.side().current_id(), Some("agents"));
    let after = screen(&mut app, w, h);
    assert!(
        after.contains("Agents") && after.contains("no subagents yet"),
        "{after}"
    );
    assert_ne!(after, before);
}

#[test]
fn alt_backslash_never_ends_with_nothing_on_screen() {
    let (w, h) = (120, 40);
    let mut app = quiet();
    let bare = screen(&mut app, w, h);
    toggle(&mut app);
    assert!(app.side().collapsed());
    let rail = screen(&mut app, w, h);
    assert_ne!(rail, bare, "collapsed shows the rail");
    toggle(&mut app);
    assert!(!app.side().collapsed());
    let drawn = screen(&mut app, w, h);
    assert_ne!(drawn, rail, "expanding shows the column again");
    assert!(drawn.lines().next().unwrap_or("").contains("Agents"), "{drawn:?}");
}

/// Below eighty columns the expanded column takes the body over: the view shows in place of the chat, full width, and
/// has the keys. `alt+\`, `Esc` and the header's `»` give the chat back as the rail.
const CHAT: &str = "chat text";

#[test]
fn a_tab_key_below_eighty_columns_takes_the_body_over() {
    let mut app = with_runs();
    app.handle_ui(a_message(CHAT), Instant::now());
    let before = screen(&mut app, 70, 30);
    assert!(app.side().shows_rail() && before.contains(CHAT), "{before}");
    alt(&mut app, '1');
    assert!(app.side().takes_over() && app.side().focused());
    let taken = screen(&mut app, 70, 30);
    assert!(!taken.contains(CHAT), "the chat is taken over:\n{taken}");
    assert!(taken.contains("Agents"), "the view is drawn in its place:\n{taken}");
    assert!(
        !taken.contains('║'),
        "a takeover has the whole width, no divider: {taken}"
    );
    assert!(!taken.contains("needs 80 columns"), "no reason is said any more");
}

/// The phone's two sizes: nothing expanded keeps the rail, the expanded column takes the body over, and `Esc` gives
/// back the chat exactly as it was.
#[test]
fn narrow_screens_show_the_rail_the_takeover_and_the_chat_back() {
    for (w, h) in [(48, 30), (60, 20)] {
        let mut app = with_runs();
        app.handle_ui(a_message(CHAT), Instant::now());
        let rail = screen(&mut app, w, h);
        assert!(app.side().shows_rail() && !app.side().takes_over());
        assert_snapshot!(format!("narrow_{w}x{h}_rail"), rail);
        // Diagrams, empty: the Agents rows carry the wall clock, a snapshot of them would change with the hour.
        alt(&mut app, '2');
        let taken = screen(&mut app, w, h);
        assert!(!taken.contains(CHAT), "{w}x{h} taken over:\n{taken}");
        assert!(taken.contains("Diagrams"), "{w}x{h} the view is drawn:\n{taken}");
        assert_snapshot!(format!("narrow_{w}x{h}_taken"), taken);
        key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(
            app.side().takes_over() && !app.side().focused(),
            "{w}x{h}: Esc gives the keys back only"
        );
        toggle(&mut app);
        assert!(app.side().collapsed() && !app.side().takes_over());
        let back = screen(&mut app, w, h);
        assert!(back.contains(CHAT), "{w}x{h} back to the chat");
        assert!(
            back.contains("Side panel hidden"),
            "{w}x{h}: alt+\\ hides the column with its notice"
        );
    }
}

#[test]
fn alt_backslash_takes_the_body_over_and_gives_it_back() {
    let mut app = with_runs();
    app.handle_ui(a_message(CHAT), Instant::now());
    let _ = screen(&mut app, 48, 30);
    toggle(&mut app);
    assert!(
        app.side().takes_over() && app.side().focused(),
        "alt+\\ opens the takeover with the keys"
    );
    assert!(!screen(&mut app, 48, 30).contains(CHAT));
    toggle(&mut app);
    assert!(
        app.side().collapsed() && !app.side().focused(),
        "alt+\\ gives the chat back"
    );
    assert!(screen(&mut app, 48, 30).contains(CHAT));
    toggle(&mut app);
    assert!(app.side().takes_over());
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(
        app.side().takes_over() && !app.side().focused(),
        "Esc gives the keys back and the takeover stays"
    );
    assert!(!screen(&mut app, 48, 30).contains(CHAT));
    toggle(&mut app);
    assert!(
        app.side().collapsed() && !app.side().takes_over(),
        "alt+\\ gives the chat back"
    );
    assert!(screen(&mut app, 48, 30).contains(CHAT));
}

#[test]
fn a_taken_over_view_has_the_keys_and_the_keys_reach_it() {
    let mut app = with_runs();
    app.handle_ui(a_message(CHAT), Instant::now());
    let _ = screen(&mut app, 48, 30);
    alt(&mut app, '2');
    assert_eq!(app.side().current_id(), Some("diagrams"));
    assert!(app.side().focused(), "the tab key hands over the keys");
    key(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
    assert!(
        app.side().focused(),
        "a key the view does not use keeps the focus on it"
    );
    // A tab key on the takeover switches the view; the chat stays behind it.
    alt(&mut app, '1');
    assert_eq!(app.side().current_id(), Some("agents"));
    assert!(app.side().takes_over());
    assert!(!screen(&mut app, 48, 30).contains(CHAT));
}

#[test]
fn the_header_button_gives_the_body_back_on_a_narrow_screen() {
    let (w, h) = (48, 30);
    let mut app = with_runs();
    app.handle_ui(a_message(CHAT), Instant::now());
    let _ = screen(&mut app, w, h);
    alt(&mut app, '1');
    buffer(&mut app, w, h);
    // The header's collapse button is the last three columns of its row.
    click(&mut app, w - 2, 0);
    assert!(
        app.side().collapsed() && !app.side().takes_over(),
        "the button gives the chat back"
    );
    assert!(screen(&mut app, w, h).contains(CHAT));
}

/// A phone has no Alt key: its rail's icon is what reaches a tab, and a tap there takes the body over.
#[test]
fn a_rail_icon_tap_at_48_columns_takes_the_body_over() {
    let (w, h) = (48, 30);
    let mut app = with_runs();
    app.handle_ui(a_message(CHAT), Instant::now());
    buffer(&mut app, w, h);
    assert!(app.side().shows_rail() && !app.side().takes_over());
    let (x, y) = icon_at(&app, w, 0);
    click(&mut app, x, y);
    assert!(
        app.side().takes_over() && app.side().focused(),
        "the tap takes the body over"
    );
    buffer(&mut app, w, h);
    assert!(!screen(&mut app, w, h).contains(CHAT));
}

#[test]
fn a_rail_icon_click_at_sixty_columns_takes_the_body_over() {
    let (w, h) = (60, 20);
    let mut app = with_runs();
    app.handle_ui(a_message(CHAT), Instant::now());
    buffer(&mut app, w, h);
    assert!(app.side().shows_rail());
    let (x, y) = icon_at(&app, w, 0);
    click(&mut app, x, y);
    assert!(
        app.side().takes_over() && app.side().focused(),
        "the icon takes the body over"
    );
    buffer(&mut app, w, h);
    assert!(!screen(&mut app, w, h).contains(CHAT));
}

/// A resize across the threshold while a view is taken over: wider gives the normal column beside the chat, narrower
/// takes the body over again.
#[test]
fn a_resize_across_eighty_columns_switches_between_takeover_and_column() {
    let mut app = with_runs();
    app.handle_ui(a_message(CHAT), Instant::now());
    let _ = screen(&mut app, 70, 30);
    alt(&mut app, '1');
    assert!(!screen(&mut app, 70, 30).contains(CHAT));
    let wide = screen(&mut app, 120, 30);
    assert!(
        wide.contains(CHAT) && wide.contains("Agents"),
        "the column beside the chat: {wide}"
    );
    assert!(!app.side().takes_over());
    assert!(!screen(&mut app, 70, 30).contains(CHAT), "narrower takes over again");
    assert!(app.side().takes_over());
}

#[test]
fn a_saved_collapsed_layout_is_restored_and_saved_again_on_change() {
    let saved: Rc<RefCell<Vec<(bool, String)>>> = Rc::default();
    let sink = Rc::clone(&saved);
    let mut app = quiet().with_side_layout(
        true,
        Some("diagrams".into()),
        Box::new(move |collapsed, tab| sink.borrow_mut().push((collapsed, tab.to_owned()))),
    );
    app.handle_ui(
        UiRequest::SetRuns(vec![run("scout-1", RunStatus::Running)]),
        Instant::now(),
    );
    let buf = buffer(&mut app, 120, 40);
    assert!(app.side().shows_rail());
    assert_eq!(app.side().current_id(), Some("diagrams"));
    assert_snapshot!("restored_rail_120x40", region(&buf, column_x(&app, 120)));
    assert!(saved.borrow().is_empty(), "restoring saves nothing");
    toggle(&mut app);
    assert_eq!(*saved.borrow(), vec![(false, "diagrams".to_owned())]);
    leave_welcome(&mut app);
    alt(&mut app, '1');
    assert_eq!(saved.borrow().last(), Some(&(false, "agents".to_owned())));
}

#[test]
fn a_restored_expanded_layout_on_an_empty_tab_draws_its_column() {
    // The operator's ui-prefs said expanded, on Todo; with no task list yet the column used to be drawn nowhere, not even
    // as the rail, so the tabs could not be seen or reached with the pointer. A message is on screen: the welcome holds
    // a restored column as the rail (see `the_welcome_screen_of_a_restored_expanded_layout_shows_the_rail`).
    let mut app = quiet().with_side_layout(false, Some("todo".into()), Box::new(|_, _| {}));
    app.handle_ui(a_message("hello"), Instant::now());
    let buf = buffer(&mut app, 140, 40);
    assert_eq!(app.side().current_id(), Some("todo"));
    assert!(app.side().asked(), "the restored expanded layout counts as asked for");
    let top: String = (0..140).map(|x| buf[(x, 0)].symbol()).collect();
    assert!(
        top.contains("Todo"),
        "the column is on screen with Todo's header: {top:?}"
    );
    // A restored collapsed layout is the rail, as before.
    let mut rail = quiet().with_side_layout(true, Some("todo".into()), Box::new(|_, _| {}));
    let _ = buffer(&mut rail, 140, 40);
    assert!(rail.side().shows_rail() && !rail.side().asked());
}

#[test]
fn an_unknown_saved_tab_is_ignored() {
    let app = quiet().with_side_layout(false, Some("nope".into()), Box::new(|_, _| {}));
    assert_eq!(app.side().current_id(), Some("agents"));
}

#[test]
fn the_toggle_is_rebindable() {
    let mut app = with_runs();
    app.set_keybindings(
        Keymap::from_json(r#"{"app.sidePanel.toggle": "alt+b"}"#),
        Instant::now(),
    );
    toggle(&mut app);
    assert!(!app.side().collapsed(), "the old key does nothing");
    alt(&mut app, 'b');
    assert!(app.side().collapsed());
}

#[test]
fn the_toggle_says_what_it_did_and_how_to_undo_it() {
    let mut app = quiet();
    buffer(&mut app, 120, 30);
    toggle(&mut app);
    let said = screen(&mut app, 120, 30);
    assert!(
        said.contains("Side panel hidden: click an icon or alt+\\ to bring it back"),
        "collapsing a column always says how to bring it back: {said}"
    );
    // The first expand of the session names the tabs, in strip order, with the keys that reach them.
    toggle(&mut app);
    let said = screen(&mut app, 120, 30);
    assert!(
        said.contains("tabs: 1 Agents · 2 Diagrams · 3 Files · 4 Git · 5 Notes · 6 Todo · 7 Jobs · 8 Board"),
        "the tab order is said once: {said}"
    );
    // Said once: a second collapse and expand queues no second copy of it (the first is still on screen).
    toggle(&mut app);
    toggle(&mut app);
    let said = screen(&mut app, 120, 30);
    assert_eq!(
        said.lines().filter(|l| l.contains("tabs: 1 Agents")).count(),
        1,
        "said once a session: {said}"
    );
}

/// The header slot of `icon` on a `w` x `h` screen: the cell of its glyph. The strip is at the right, so the last
/// occurrence is the slot (the header's left part also shows the current view's glyph).
fn header_icon_at(app: &mut App, w: u16, h: u16, icon: ViewIcon) -> (u16, u16) {
    let buf = buffer(app, w, h);
    let glyph = side_icons::glyph(icon, IconMode::Unicode);
    let x = (0..w)
        .rev()
        .find(|&x| buf[(x, 0)].symbol() == glyph)
        .expect("the tab's glyph is in the strip");
    (x, 0)
}

#[test]
fn the_glyph_of_the_open_tab_keeps_the_column_and_takes_its_keys() {
    // The operator clicks the tab he is looking at to type into it: the click must hand the column the keys, not put
    // it away (only the collapse button and alt+\ do that).
    let (w, h) = (160, 40);
    let mut app = with_runs();
    leave_welcome(&mut app);
    buffer(&mut app, w, h);
    alt(&mut app, '3');
    assert_eq!(app.side().current_id(), Some("files"));
    assert!(!app.side().collapsed());
    let (x, y) = header_icon_at(&mut app, w, h, ViewIcon::Files);
    click(&mut app, x, y);
    assert!(!app.side().collapsed(), "the column stays");
    assert!(app.side().focused(), "and the tab takes the keys");
    buffer(&mut app, w, h);
    assert!(!app.side().shows_rail());
}

#[test]
fn another_glyph_while_open_switches_and_the_column_stays() {
    let (w, h) = (160, 40);
    let mut app = with_runs();
    leave_welcome(&mut app);
    buffer(&mut app, w, h);
    alt(&mut app, '3');
    let (x, y) = header_icon_at(&mut app, w, h, ViewIcon::Notes);
    click(&mut app, x, y);
    assert!(
        !app.side().collapsed(),
        "a click on another tab does not close the column"
    );
    assert_eq!(app.side().current_id(), Some("notes"), "it switches to that tab");
    assert!(app.side().focused(), "and hands it the keys, as alt+6 does");
}

#[test]
fn a_rail_glyph_expands_on_that_tab_and_the_open_glyph_closes() {
    let (w, h) = (160, 40);
    let mut app = with_runs();
    buffer(&mut app, w, h);
    toggle(&mut app);
    assert!(app.side().collapsed());
    buffer(&mut app, w, h);
    let (x, y) = icon_at(&app, w, 2);
    click(&mut app, x, y);
    assert!(!app.side().collapsed(), "a rail glyph opens the column");
    assert_eq!(app.side().current_id(), Some("files"), "on its own tab");
    // Drawn between the click's events, as the app's loop does: the header's own hits are what the second click sees.
    // The same glyph, now the open tab's, keeps the column and takes its keys: collapsing is the button's job.
    let (x, y) = header_icon_at(&mut app, w, h, ViewIcon::Files);
    click(&mut app, x, y);
    assert!(!app.side().collapsed(), "the same glyph keeps it open");
    assert!(app.side().focused(), "with the keys");
}

#[test]
fn the_welcome_screen_of_a_restored_expanded_layout_shows_the_rail() {
    // The operator's ui-prefs said expanded: a new session's welcome opens collapsed anyway, so the first screen is the
    // transcript's full width. The saved layout is kept and comes back with the first message.
    let mut app = quiet().with_side_layout(false, Some("todo".into()), Box::new(|_, _| {}));
    let shown = screen(&mut app, 100, 30);
    assert!(app.side().shows_rail(), "the welcome opens collapsed");
    assert!(!app.side().collapsed(), "the saved layout is still expanded");
    assert!(
        shown.contains(&format!("v{}", env!("CARGO_PKG_VERSION"))),
        "the welcome is on screen: {shown}"
    );
    assert_snapshot!(shown);
}

#[test]
fn a_restored_column_waits_as_the_rail_while_the_welcome_shows() {
    // A wide screen too: the welcome holds the restored column back at every width, not only where an open column would
    // squeeze it.
    let wide = PanelSettings {
        width_pct: 65,
        ..PanelSettings::default().with_low_motion(true)
    };
    for (w, h) in [(120, 40), (200, 50)] {
        let mut app = App::new(Theme::default())
            .with_panel_settings(wide.clone())
            .with_side_layout(false, Some("todo".into()), Box::new(|_, _| {}));
        let _ = buffer(&mut app, w, h);
        assert!(app.side().shows_rail(), "the welcome opens collapsed at {w}");
        assert!(!app.side().collapsed(), "the saved layout is still expanded");
    }
    // The first message takes the welcome away: the column the layout asked for is drawn, still expanded.
    let mut app = quiet().with_side_layout(false, Some("todo".into()), Box::new(|_, _| {}));
    let _ = buffer(&mut app, 120, 40);
    app.handle_ui(a_message("the first message"), Instant::now());
    let _ = buffer(&mut app, 120, 40);
    assert!(!app.side().shows_rail(), "the column comes back with the message");
    assert_eq!(app.side().current_id(), Some("todo"));
}

#[test]
fn the_toggle_opens_the_rail_the_welcome_shows() {
    let mut app = quiet().with_side_layout(false, Some("todo".into()), Box::new(|_, _| {}));
    let _ = buffer(&mut app, 200, 50);
    assert!(app.side().shows_rail());
    // The key that opens a rail opens it at once, not after a first press that collapses what only looks collapsed.
    toggle(&mut app);
    let _ = buffer(&mut app, 200, 50);
    assert!(!app.side().shows_rail() && !app.side().collapsed(), "alt+\\ opens it");
    // The operator asked for it: the welcome no longer holds it back, on this frame or the next.
    let _ = buffer(&mut app, 200, 50);
    assert!(!app.side().shows_rail(), "it stays open over the welcome");
    // A second press collapses it as ever (the rail is the operator's own choice now).
    toggle(&mut app);
    assert!(app.side().collapsed());
}

/// The same app with animation on: a tab switch slides, and the slide draws both views into scratch buffers.
fn animated_with_runs() -> App {
    let mut app = App::new(Theme::default()).with_welcome_env(welcome_env);
    let runs = vec![run("scout-1", RunStatus::Running), run("builder-2", RunStatus::Running)];
    app.handle_ui(UiRequest::SetRuns(runs), Instant::now());
    app
}

/// Every size from 1x1 to 40x12, with the rail, the takeover, each built-in tab and the chat back, with and without
/// animation: nothing panics on a tiny screen. The pty scenario resizes through 20x6 while it cycles the tabs (animated),
/// and the app must stay up there.
/// The rail, the takeover, each built-in tab and the chat back on a `w` x `h` screen, animated or not.
fn the_rail_takeover_and_tabs_at(animated: bool, w: u16, h: u16) {
    let mut app = if animated { animated_with_runs() } else { with_runs() };
    app.handle_ui(a_message(CHAT), Instant::now());
    let _ = screen(&mut app, w, h);
    alt(&mut app, '\\');
    let _ = screen(&mut app, w, h);
    for digit in ['1', '2', '3', '4', '5', '6', '7', '8'] {
        alt(&mut app, digit);
        let _ = screen(&mut app, w, h);
    }
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    let _ = screen(&mut app, w, h);
}

#[test]
fn the_takeover_and_the_rail_draw_at_every_small_size() {
    let sizes = (1..=40u16).flat_map(|w| (1..=12u16).map(move |h| (w, h)));
    for animated in [false, true] {
        for (w, h) in sizes.clone() {
            the_rail_takeover_and_tabs_at(animated, w, h);
        }
    }
}
