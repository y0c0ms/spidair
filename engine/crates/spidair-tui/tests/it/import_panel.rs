//! `/import-providers` as an overlay: its three screens at 120x40 (snapshots, fixture data), and the keys: tick,
//! keep or replace on a conflict, the hand-off to `/login`, Esc back a step.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::overlay::import::{ApplyDone, HarnessEntry, ImportRequest, ImportUpdate, PickData, PickRow};

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), Instant::now())
}

fn update(app: &mut App, u: ImportUpdate) {
    app.handle_ui(UiRequest::ImportProviders(u), Instant::now());
}

fn screen(app: &mut App) -> String {
    let (width, height) = (120, 40);
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let rows: Vec<String> = (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect();
    rows.join("\n")
}

fn harness(id: &str, label: &str, summary: &str, available: bool) -> HarnessEntry {
    HarnessEntry {
        id: id.into(),
        label: label.into(),
        summary: summary.into(),
        available,
    }
}

fn entries() -> Vec<HarnessEntry> {
    vec![
        harness("omp", "oh-my-pi (omp)", "not installed", false),
        harness("pi", "Pi", "2 keys, 1 endpoint", true),
        harness("claude", "Claude Code", "1 sign-in", true),
        harness("opencode", "OpenCode", "opencode auth.json: not valid JSON", false),
        harness("google", "Antigravity / Google Cloud", "1 sign-in, 1 endpoint", true),
    ]
}

fn row(id: &str, what: &str) -> PickRow {
    PickRow {
        id: id.into(),
        label: id.into(),
        what: what.into(),
        ticked: true,
        tickable: true,
        conflict: false,
        sign_in: None,
    }
}

fn pick() -> PickData {
    let mut conflict = row("openai", "conflict: keep or replace");
    conflict.conflict = true;
    let mut same = row("groq", "already imported");
    same.ticked = false;
    same.tickable = false;
    let mut oauth = row("anthropic", "sign in again");
    oauth.ticked = false;
    oauth.tickable = false;
    oauth.sign_in = Some("anthropic".into());
    PickData {
        harness: "pi".into(),
        label: "Pi".into(),
        rows: vec![row("mistral", "key copied"), conflict, same, oauth],
        notes: vec!["gcloud: configurations could not be listed".into()],
    }
}

/// An app with the panel open, past detection.
fn opened() -> App {
    let mut app = App::new(Theme::default());
    for c in "/import-providers".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ImportProviders(ImportRequest::Detect)),
        "opening asks the host to detect"
    );
    update(&mut app, ImportUpdate::Detected(entries()));
    app
}

fn to_pick(app: &mut App) {
    assert_eq!(
        press(app, KeyCode::Enter),
        Some(AppCommand::ImportProviders(ImportRequest::Plan("pi".into())))
    );
    update(app, ImportUpdate::Picked(pick()));
}

#[test]
fn import_panel_detect_screen_120x40() {
    let mut app = opened();
    assert_snapshot!(screen(&mut app));
}

#[test]
fn import_panel_pick_screen_120x40() {
    let mut app = opened();
    to_pick(&mut app);
    assert_snapshot!(screen(&mut app));
}

#[test]
fn import_panel_result_screen_120x40() {
    let mut app = opened();
    to_pick(&mut app);
    // The panel takes `Applied` only once the apply was asked for: the action row, then replace.
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('r'));
    update(&mut app, ImportUpdate::Applied(done()));
    let text = screen(&mut app);
    assert!(text.contains("mistral  added"), "the result is shown:\n{text}");
    assert_snapshot!(text);
}

fn done() -> ApplyDone {
    ApplyDone {
        lines: vec![
            "mistral  added".into(),
            "openai  replaced".into(),
            "groq  already imported".into(),
            "anthropic  sign in: /login anthropic".into(),
        ],
        sign_in: vec!["anthropic".into()],
    }
}

#[test]
fn not_installed_rows_are_skipped_by_the_cursor() {
    let mut app = opened();
    // The cursor starts on Pi (omp is not installed); Down goes to Claude Code, not to OpenCode's error row.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ImportProviders(ImportRequest::Plan("google".into())))
    );
    let mut app = opened();
    press(&mut app, KeyCode::Up);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ImportProviders(ImportRequest::Plan("pi".into()))),
        "Up stays on the first installed row"
    );
}

#[test]
fn space_ticks_and_unticks_and_a_dimmed_row_stays_off() {
    let mut app = opened();
    to_pick(&mut app);
    assert!(screen(&mut app).contains("[x] mistral"));
    press(&mut app, KeyCode::Char(' '));
    let text = screen(&mut app);
    assert!(text.contains("[ ] mistral"), "{text}");
    assert!(text.contains("Import selected (1)"), "{text}");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char(' '));
    assert!(
        screen(&mut app).contains("[ ] groq"),
        "an already-imported row cannot be ticked"
    );
}

#[test]
fn a_conflict_asks_keep_or_replace_then_applies() {
    let mut app = opened();
    to_pick(&mut app);
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(press(&mut app, KeyCode::Enter), None, "the conflict is asked first");
    let text = screen(&mut app);
    assert!(text.contains("openai already has a different one stored"), "{text}");
    assert_eq!(
        press(&mut app, KeyCode::Char('r')),
        Some(AppCommand::ImportProviders(ImportRequest::Apply {
            harness: "pi".into(),
            ids: vec!["mistral".into(), "openai".into()],
            replace: vec!["openai".into()],
        }))
    );
}

#[test]
fn keep_leaves_the_row_out_of_replace() {
    let mut app = opened();
    to_pick(&mut app);
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        press(&mut app, KeyCode::Char('k')),
        Some(AppCommand::ImportProviders(ImportRequest::Apply {
            harness: "pi".into(),
            ids: vec!["mistral".into(), "openai".into()],
            replace: vec![],
        }))
    );
}

#[test]
fn enter_on_a_sign_in_row_hands_off_to_login_and_closes() {
    let mut app = opened();
    to_pick(&mut app);
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::Login("anthropic".into()))
    );
    assert!(!app.overlay_open());
}

#[test]
fn the_result_screen_hands_off_the_left_over_sign_in() {
    let mut app = opened();
    to_pick(&mut app);
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert!(press(&mut app, KeyCode::Char('r')).is_some());
    update(&mut app, ImportUpdate::Applied(done()));
    assert!(screen(&mut app).contains("anthropic  sign in: /login anthropic"));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::Login("anthropic".into()))
    );
    assert!(!app.overlay_open());
}

#[test]
fn nothing_ticked_says_so_and_sends_nothing() {
    let mut app = opened();
    to_pick(&mut app);
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char(' '));
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(screen(&mut app).contains("nothing is ticked"));
}

#[test]
fn esc_goes_back_a_step_then_closes() {
    let mut app = opened();
    to_pick(&mut app);
    assert_eq!(
        press(&mut app, KeyCode::Esc),
        Some(AppCommand::ImportProviders(ImportRequest::Detect)),
        "back to the harness list, detected again"
    );
    assert!(app.overlay_open());
    update(&mut app, ImportUpdate::Detected(entries()));
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(!app.overlay_open());
}

#[test]
fn a_failed_step_shows_its_text() {
    let mut app = opened();
    assert!(press(&mut app, KeyCode::Enter).is_some());
    update(&mut app, ImportUpdate::Failed("Pi: auth.json is not valid JSON".into()));
    assert!(screen(&mut app).contains("Pi: auth.json is not valid JSON"));
}

/// A result longer than the panel is read with the arrows and by the page; in a list they move the cursor and the
/// window follows it again.
#[test]
fn a_long_result_is_read_on_and_a_list_follows_its_cursor() {
    let mut app = opened();
    press(&mut app, KeyCode::Enter);
    let mut data = pick();
    data.rows = (0..30).map(|i| row(&format!("p{i:02}"), "key copied")).collect();
    update(&mut app, ImportUpdate::Picked(data));
    let first = screen(&mut app);
    press(&mut app, KeyCode::PageDown);
    assert_ne!(screen(&mut app), first, "a page further");
    press(&mut app, KeyCode::PageUp);
    assert_eq!(screen(&mut app), first);
    press(&mut app, KeyCode::PageDown);
    press(&mut app, KeyCode::Down);
    assert!(screen(&mut app).contains("p00"), "the cursor's window again");
    press(&mut app, KeyCode::PageDown);
    press(&mut app, KeyCode::Up);
    assert!(screen(&mut app).contains("p00"), "after Up too");

    // Down to the action row, past the last of the 30.
    for _ in 0..40 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    let lines = (0..60).map(|i| format!("result {i:02}")).collect();
    update(&mut app, ImportUpdate::Applied(ApplyDone { lines, ..done() }));
    let top = screen(&mut app);
    assert!(top.contains("result 00"), "{top}");
    press(&mut app, KeyCode::Down);
    let down = screen(&mut app);
    assert!(!down.contains("result 00") && down.contains("result 01"), "{down}");
    press(&mut app, KeyCode::Up);
    assert_eq!(screen(&mut app), top);
    press(&mut app, KeyCode::PageDown);
    let paged = screen(&mut app);
    assert!(
        !paged.contains("result 04") && paged.contains("result 05"),
        "a page is five rows: {paged}"
    );
    press(&mut app, KeyCode::PageUp);
    assert_eq!(screen(&mut app), top);

    // Page Up goes back one page, and the arrows go on from there a row at a time.
    press(&mut app, KeyCode::PageDown);
    press(&mut app, KeyCode::PageDown);
    press(&mut app, KeyCode::PageUp);
    assert_eq!(screen(&mut app), paged, "one page back, not to the top");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Up);
    let back = screen(&mut app);
    assert!(!back.contains("result 05") && back.contains("result 06"), "{back}");
}
