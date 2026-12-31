//! The app around the Browser tab: who gets a key or a mouse event, what the host and the agent's connection change, and what the
//! model reads. The tests with a page run on a real hidden display; without `Xvfb` they pass.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_browser_view::{CaptionPhase, PauseReason, ViewEvent};

use super::super::{App, AppCommand};
use crate::panel::browser_feed::{BrowserFeed, BrowserRequest};
use crate::panel::image::Caps;
use crate::panel::settings::PanelSettings;
use crate::panel::side::live_browser::LiveBrowser;
use crate::theme::Theme;
// What only the tests with a display, a terminal or an opener of their own use: those are Linux's.
#[cfg(target_os = "linux")]
use {
    crate::commands::CommandData,
    crate::overlay::{ModelPanel, Overlay},
    crate::panel::browser_feed::FeedCommand,
    crate::panel::image::ImageMode,
    crate::theme::Token,
    crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind},
    std::sync::Arc,
};

fn app(auto_open: bool) -> App {
    let mut settings = PanelSettings::default().with_browser_tab(true).with_low_motion(true);
    settings.auto_open_browser = auto_open;
    App::new(Theme::default())
        .with_browser_caps(Caps {
            kitty: true,
            ..Caps::default()
        })
        .with_panel_settings(settings)
}

fn view(app: &App) -> &LiveBrowser {
    app.side.view::<LiveBrowser>().unwrap()
}

fn draw(app: &mut App) {
    app.tick(Instant::now());
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
}

fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn status(driving: bool, reason: Option<PauseReason>) -> ViewEvent {
    ViewEvent::Status {
        driving,
        tab_id: None,
        reason,
    }
}

#[test]
fn the_model_reads_who_has_the_browser() {
    let mut app = app(false);
    let ask = |app: &mut App| app.browser_request(BrowserRequest::Status);
    assert_eq!(
        ask(&mut app),
        "The browser is not open in the Browser tab. The agent is not driving the browser."
    );
    app.live_browser_events(&[status(true, None)]);
    assert!(ask(&mut app).ends_with("The agent is driving the browser."));
    app.live_browser_events(&[status(false, Some(PauseReason::User))]);
    assert!(ask(&mut app).ends_with("The operator has control; the agent is paused until he lets it go on."));
    assert!(
        App::new(Theme::default())
            .browser_request(BrowserRequest::Status)
            .starts_with("The Browser tab is off")
    );
}

#[test]
fn what_the_agent_does_reaches_the_tab() {
    let mut app = app(false);
    let before = app.side.current_id();
    app.live_browser_events(&[
        status(true, None),
        ViewEvent::Caption {
            tab_id: None,
            phase: CaptionPhase::Start,
            text: "click \"Go\"".into(),
        },
        ViewEvent::Caption {
            tab_id: None,
            phase: CaptionPhase::End,
            text: "scroll".into(),
        },
        ViewEvent::Nav {
            tab_id: None,
            url: "https://a.example/".into(),
            title: None,
            can_back: false,
            can_forward: false,
        },
    ]);
    assert_eq!(
        view(&app).agent().step.as_deref(),
        Some("scroll"),
        "the last step stays"
    );
    assert_eq!(app.side.current_id(), before, "panel.autoOpenBrowser is off");
    app.browser_request(BrowserRequest::Close);
    assert!(!view(&app).agent().driving);
}

#[test]
fn a_failed_start_is_said_in_the_tab() {
    let mut app = app(true);
    app.select_view("browser");
    app.side.set_focused(true);
    app.browser_request(BrowserRequest::OpenFailed("Xvfb is not installed.".into()));
    app.tick(Instant::now());
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let screen = terminal.backend().to_string();
    // Where there is a display the tab says why it did not start.
    let wanted = if cfg!(any(target_os = "linux", windows)) {
        "Xvfb is not installed."
    } else {
        // The first words of the card: the sentence wraps in a narrow column.
        "The live browser does"
    };
    assert!(screen.contains(wanted), "{screen}");
}

#[test]
fn ctrl_x_is_the_tabs_only_while_it_is_shown_and_f6_works_from_anywhere() {
    let mut app = app(false);
    app.live_browser_events(&[status(true, None)]);
    let ctrl_x = key(KeyCode::Char('x'), KeyModifiers::CONTROL);
    app.side.select("browser");
    assert!(!app.browser_key(ctrl_x), "nothing was drawn yet");
    app.side.select("agents");
    draw(&mut app);
    assert!(!app.browser_key(ctrl_x), "another tab is shown");
    app.select_view("browser");
    app.side.set_focused(true);
    draw(&mut app);
    app.side.set_focused(false);
    assert!(app.browser_key(ctrl_x));
    app.side.set_collapsed(true);
    draw(&mut app);
    assert!(!app.browser_key(ctrl_x), "only the icons are shown");
    assert!(!app.browser_key(key(KeyCode::Char('q'), KeyModifiers::NONE)));

    app.dirty = false;
    assert!(app.browser_key(key(KeyCode::F(6), KeyModifiers::NONE)));
    assert!(app.side.focused() && app.dirty);
    if cfg!(any(target_os = "linux", windows)) {
        assert!(matches!(app.live_browser_wants(), Some(AppCommand::OpenBrowser(_))));
        assert!(app.live_browser_wants().is_none(), "asked once");
    }
    assert!(!App::new(Theme::default()).browser_key(key(KeyCode::F(6), KeyModifiers::NONE)));
}

/// F6 asks for the browser wherever the keys are: at the prompt, or with a file open in the main area.
#[cfg(target_os = "linux")]
#[test]
fn f6_opens_the_browser_from_the_prompt_and_beside_an_open_file() {
    let f6 = || Event::Key(key(KeyCode::F(6), KeyModifiers::NONE));
    let mut at_prompt = app(false);
    let asked = at_prompt.handle_terminal(f6(), Instant::now());
    assert!(matches!(asked, Some(AppCommand::OpenBrowser(_))), "{asked:?}");

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, "text").unwrap();
    let mut beside = app(false);
    beside.edit.open(file, None);
    beside.edit.blur();
    assert!(beside.edit.is_open());
    let asked = beside.handle_terminal(f6(), Instant::now());
    assert!(matches!(asked, Some(AppCommand::OpenBrowser(_))), "{asked:?}");
}

#[test]
fn the_agents_news_draw_the_screen_and_its_end_leaves_nobody_driving() {
    let mut app = app(false);
    assert!(!app.poll_browser(), "not connected");
    let (events, rx) = std::sync::mpsc::channel();
    let (tx, _commands) = tokio::sync::mpsc::unbounded_channel();
    app.browser_request(BrowserRequest::Open(BrowserFeed::from_channels(rx, tx)));
    assert!(!app.poll_browser(), "no news");
    events.send(status(true, None)).unwrap();
    assert!(app.poll_browser() && view(&app).agent().driving);
    drop(events);
    assert!(app.poll_browser() && !view(&app).agent().driving);
    assert!(!app.poll_browser(), "said once");
}

/// A file being edited keeps its keys; F6 is none of them and still goes to the browser.
#[cfg(target_os = "linux")]
#[test]
fn f6_opens_the_browser_while_a_file_is_edited() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, "text").unwrap();
    let mut app = app(false);
    app.edit.open(file, None);
    assert!(app.edit.is_focused());
    let asked = app.handle_terminal(Event::Key(key(KeyCode::F(6), KeyModifiers::NONE)), Instant::now());
    assert!(matches!(asked, Some(AppCommand::OpenBrowser(_))), "{asked:?}");
}

/// A copy of this test has a desktop of its own, with an opener that only writes down what it was given: the tab of a
/// terminal without pictures hands it the page's address, and the app says so.
#[cfg(target_os = "linux")]
#[test]
fn the_page_is_handed_to_the_desktops_opener_and_the_app_says_so() {
    use std::os::unix::fs::PermissionsExt as _;
    const CHILD: &str = "SPIDAIR_TEST_OPEN_URL";
    if let Some(dir) = std::env::var_os(CHILD) {
        let mut app = App::new(Theme::default())
            .with_browser_caps(Caps::default())
            .with_panel_settings(PanelSettings::default().with_browser_tab(true).with_low_motion(true));
        app.select_view("browser");
        app.side.set_focused(true);
        app.side
            .view_mut::<LiveBrowser>()
            .unwrap()
            .set_url("https://a.example/page".into());
        // The first frame shows the tab; the tick after it learns what the terminal can show.
        draw(&mut app);
        draw(&mut app);
        app.handle_terminal(Event::Key(key(KeyCode::Enter, KeyModifiers::NONE)), Instant::now());
        app.tick(Instant::now());
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let screen = terminal.backend().to_string();
        assert!(screen.contains("Opened https://a.example/page"), "{screen}");
        let opened = std::path::Path::new(&dir).join("opened");
        let got = || std::fs::read_to_string(&opened).unwrap_or_default();
        let end = Instant::now() + std::time::Duration::from_secs(5);
        while got() != "https://a.example/page\n" {
            assert!(Instant::now() < end, "{:?}", got());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("xdg-open");
    let script = format!("#!/bin/sh\necho \"$@\" >> {}/opened\n", dir.path().display());
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let ran = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "app::live_browser::tests::the_page_is_handed_to_the_desktops_opener_and_the_app_says_so",
        ])
        .env(CHILD, dir.path())
        .env("PATH", dir.path())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ran.stdout);
    assert!(ran.status.success() && said.contains("1 passed"), "{said}");
}

#[test]
fn f6_opens_a_column_that_is_shut() {
    let mut app = app(false);
    app.side.set_collapsed(true);
    draw(&mut app);
    assert!(app.browser_key(key(KeyCode::F(6), KeyModifiers::NONE)));
    assert!(!app.side.collapsed() && app.side.focused());
    assert_eq!(app.side.current_id(), Some("browser"));
}

/// A connected browser that says nothing sets no timer: the UI thread sleeps as long as it would without one. Its news wake
/// the thread, whichever of the two was there first.
#[test]
fn a_connected_browser_sets_no_timer_and_is_given_the_wake() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let feed = || {
        let (events, rx) = std::sync::mpsc::channel();
        let (tx, commands) = tokio::sync::mpsc::unbounded_channel();
        ((events, commands), BrowserFeed::from_channels(rx, tx))
    };
    let mut app = app(false);
    let now = Instant::now() + std::time::Duration::from_secs(60);
    app.tick(now);
    let without = app.next_wake(now);
    let (_first, opened) = feed();
    app.browser_request(BrowserRequest::Open(opened));
    app.tick(now);
    assert_eq!(app.next_wake(now), without);

    let times = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&times);
    app.wake_for_browser(Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
    }));
    assert_eq!(times.load(Ordering::SeqCst), 1, "the feed that was there");
    let (_second, opened) = feed();
    app.browser_request(BrowserRequest::Open(opened));
    assert_eq!(times.load(Ordering::SeqCst), 2, "one that comes later");
}

/// The tabs hear what the terminal shows once one that draws pictures is on the screen.
#[cfg(target_os = "linux")]
#[test]
fn the_tab_learns_that_the_terminal_shows_no_pictures_when_it_is_shown() {
    let keys = |app: &App| {
        use crate::panel::side::SideView as _;
        view(app).key_help().len()
    };
    let without_pictures = |images| {
        let mut app = App::new(Theme::default())
            .with_browser_caps(Caps::default())
            .with_panel_settings(PanelSettings::default().with_browser_tab(true));
        app.panel.images = images;
        app
    };
    let mut app = without_pictures(ImageMode::Auto);
    app.tick(Instant::now());
    assert_eq!(
        keys(&app),
        1,
        "not asked for a tab nobody sees: enter opens the browser"
    );
    app.select_view("browser");
    app.side.set_focused(true);
    draw(&mut app);
    draw(&mut app);
    assert_eq!(keys(&app), 0, "no browser here, and no page to open elsewhere");

    let mut off = without_pictures(ImageMode::Off);
    off.select_view("browser");
    off.side.set_focused(true);
    draw(&mut off);
    draw(&mut off);
    assert_eq!(keys(&off), 1, "nothing is asked with pictures off");
}

/// Kills the app when the test ends, passed or not: a test that fails on a timeout leaves no process behind.
#[cfg(target_os = "linux")]
struct Killed(std::process::Child);

#[cfg(target_os = "linux")]
impl Drop for Killed {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

/// A copy of this test runs the app on a terminal of its own, which the first one plays: the tab is on the screen, and the
/// terminal gets its mouse back at the end, the reports of every move included.
#[cfg(target_os = "linux")]
#[test]
fn the_app_shows_the_tab_on_a_real_terminal_and_gives_the_mouse_back() {
    use std::io::{Read as _, Write as _};
    const CHILD: &str = "SPIDAIR_TEST_APP";
    if std::env::var_os(CHILD).is_some() {
        let build = || {
            let mut app = app(false).with_boot_animation(false);
            app.select_view("browser");
            app.side.set_focused(true);
            app
        };
        // The senders live on: the app ends by its keys.
        let (_events, events) = tokio::sync::mpsc::unbounded_channel();
        let (_ui, ui) = tokio::sync::mpsc::unbounded_channel();
        let (out, _commands) = tokio::sync::mpsc::unbounded_channel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(App::run(build, events, ui, out)).unwrap();
        return;
    }
    let size = nix::pty::Winsize {
        ws_row: 40,
        ws_col: 120,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pty = nix::pty::openpty(Some(&size), None).unwrap();
    let child = std::process::Command::new("setsid")
        .args(["--ctty", "--wait"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "--nocapture"])
        .arg("app::live_browser::tests::the_app_shows_the_tab_on_a_real_terminal_and_gives_the_mouse_back")
        .env(CHILD, "1")
        .env("TERM", "xterm-256color")
        .stdin(pty.slave.try_clone().unwrap())
        .stdout(pty.slave)
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut child = Killed(child);
    let mut terminal = std::fs::File::from(pty.master);
    let mut keys = terminal.try_clone().unwrap();
    let (tx, output) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut chunk = [0; 8192];
        while let Ok(read @ 1..) = terminal.read(&mut chunk) {
            tx.send(chunk[..read].to_vec()).ok();
        }
    });
    let mut seen = Vec::new();
    let mut until = |text: &str| {
        while !String::from_utf8_lossy(&seen).contains(text) {
            let more = output.recv_timeout(std::time::Duration::from_secs(20));
            seen.extend(more.unwrap_or_else(|_| panic!("no {text:?} in {}", String::from_utf8_lossy(&seen))));
        }
    };
    until("Open the browser");
    keys.write_all(b"\x03").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(100));
    keys.write_all(b"\x03").unwrap();
    until("\x1b[?1003l");
    assert!(child.0.wait().unwrap().success());
}

/// The app with a page in its Browser tab.
#[cfg(target_os = "linux")]
mod with_a_page {
    use std::ops::{Deref, DerefMut};

    use spidair_desk::Desk;
    use spidair_testkit::x_program::{Input, XProgram, wait};
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;

    struct Open {
        app: App,
        desk: Arc<Desk>,
        program: XProgram,
        commands: UnboundedReceiver<FeedCommand>,
        _events: std::sync::mpsc::Sender<ViewEvent>,
        _dir: tempfile::TempDir,
    }

    impl Deref for Open {
        type Target = App;
        fn deref(&self) -> &App {
            &self.app
        }
    }

    impl DerefMut for Open {
        fn deref_mut(&mut self) -> &mut App {
            &mut self.app
        }
    }

    fn open() -> Option<Open> {
        let dir = tempfile::tempdir().unwrap();
        let desk = match Desk::start(dir.path(), (200, 100), Arc::new(|| {})) {
            Ok(desk) => Arc::new(desk),
            Err(spidair_desk::Error::Missing) => return None,
            Err(error) => panic!("{error}"),
        };
        let program = XProgram::open(&desk.browser_env());
        let mut app = app(true);
        let (events, rx) = std::sync::mpsc::channel();
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        app.browser_request(BrowserRequest::Open(BrowserFeed::from_channels(rx, tx)));
        assert_eq!(
            commands.try_recv().ok(),
            Some(FeedCommand::Window),
            "no frames are made"
        );
        let answer = app.browser_request(BrowserRequest::Desk(Arc::clone(&desk)));
        assert!(
            answer.starts_with("The browser is open in the Browser tab."),
            "{answer}"
        );
        assert_eq!(app.side.current_id(), Some("browser"));
        draw(&mut app);
        for (step, colour) in (0_i16..).zip([0x00ff_ffff, 0x0020_4060, 0x0060_2040, 0x0040_6020, 0x0011_2233]) {
            program.draw(colour, (step * 10, step * 10), (900, 900));
        }
        wait("a drawn page", || desk.windows().drawn);
        draw(&mut app);
        assert!(app.take_kitty_write().is_some());
        program.inputs();
        Some(Open {
            app,
            desk,
            program,
            commands,
            _events: events,
            _dir: dir,
        })
    }

    impl Open {
        fn mouse_at(&mut self, kind: MouseEventKind, (column, row): (u16, u16)) -> bool {
            let event = MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            };
            self.live_browser_mouse(event, Instant::now())
        }

        /// A cell in the page.
        fn inside(&self) -> (u16, u16) {
            (self.app.side_area.x + 9, self.app.side_area.y + 9)
        }
    }

    #[test]
    fn a_click_on_the_page_gives_the_browser_every_key() {
        let Some(mut open) = open() else { return };
        let at = open.inside();
        open.side.set_focused(false);
        open.dirty = false;
        assert!(open.mouse_at(MouseEventKind::Down(MouseButton::Left), at));
        assert!(open.side.focused() && open.dirty);
        assert!(open.mouse_at(MouseEventKind::Up(MouseButton::Left), at));
        assert!(matches!(open.program.press(), Input::Press(1, ..)));
        assert!(matches!(open.program.press(), Input::Release(1, _)));

        // Ctrl+C copies there; it neither quits nor draws the app.
        open.dirty = false;
        let ctrl_c = key(KeyCode::Char('c'), KeyModifiers::CONTROL);
        for _ in 0..2 {
            assert!(open.handle_terminal(Event::Key(ctrl_c), Instant::now()).is_none());
            assert_eq!(open.program.press(), Input::Key(0x63, 4));
        }
        assert!(!open.dirty);
        let back = key(KeyCode::Char('\\'), KeyModifiers::CONTROL);
        open.handle_terminal(Event::Key(back), Instant::now());
        assert!(open.dirty && !open.side.focused());
        open.handle_terminal(Event::Key(key(KeyCode::Char('h'), KeyModifiers::NONE)), Instant::now());
        assert_eq!(open.editor.text(), "h", "the prompt has the keys");
        assert_eq!(open.program.inputs(), []);
    }

    /// Where `text` stands on the screen.
    fn place(app: &mut App, text: &str) -> (u16, u16) {
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let screen = terminal.backend().to_string();
        let (row, line) = screen
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains(text))
            .unwrap_or_else(|| panic!("{text}: {screen}"));
        // The backend prints a quote before each row.
        let column = line.split(text).next().unwrap().chars().count() - 1;
        (u16::try_from(column).unwrap(), u16::try_from(row).unwrap())
    }

    fn screen(app: &mut App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        terminal.backend().to_string()
    }

    fn click(open: &mut Open, (column, row): (u16, u16)) -> Option<AppCommand> {
        let mut last = None;
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            let event = MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            };
            last = open.handle_terminal(Event::Mouse(event), Instant::now()).or(last);
        }
        last
    }

    /// How many views on the screen have the dot of something that goes on.
    fn green_dots(app: &mut App) -> usize {
        let mut terminal = Terminal::new(TestBackend::new(200, 40)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let green = Theme::default().color(Token::Success);
        let cells = terminal.backend().buffer().content();
        cells.iter().filter(|c| c.symbol() == "•" && c.fg == green).count()
    }

    /// The browser goes on behind another tab and behind the rail: a dot says so, and only then.
    #[test]
    fn a_browser_that_is_not_on_the_screen_has_a_green_dot() {
        let Some(mut open) = open() else { return };
        assert_eq!(green_dots(&mut open), 0, "its page is there");
        open.select_view("files");
        assert_eq!(green_dots(&mut open), 1, "behind the Files tab");
        open.toggle_side(Instant::now());
        assert_eq!(green_dots(&mut open), 1, "on the rail");
        assert!(
            screen(&mut open).contains("Side panel hidden"),
            "the Files tab was hidden, not the browser"
        );
        open.select_view("browser");
        open.side.set_collapsed(true);
        assert_eq!(green_dots(&mut open), 1, "the rail has no page either");
        open.browser_request(BrowserRequest::Close);
        assert_eq!(green_dots(&mut open), 0, "closed");
    }

    #[test]
    fn hide_leaves_the_browser_running_and_says_so() {
        let Some(mut open) = open() else { return };
        let at = place(&mut open, "Hide");
        assert_eq!(at.1, open.side_area.bottom() - 1, "in the foot of the column");
        assert!(click(&mut open, at).is_none(), "nothing is closed");
        assert!(open.side.collapsed() && !open.side.focused());
        assert!(view(&open).is_running() && open.desk.is_alive());
        assert!(screen(&mut open).contains("The browser goes on"));
        assert_eq!(open.program.inputs(), [], "the page got no click");

        // The key does the same, from inside the page too; it is the way back as well.
        let hide = Event::Key(key(KeyCode::Char('\\'), KeyModifiers::ALT));
        open.handle_terminal(hide.clone(), Instant::now());
        assert!(!open.side.collapsed());
        draw(&mut open);
        let inside = open.inside();
        click(&mut open, inside);
        assert!(view(&open).has_keys());
        open.program.press();
        open.program.press();
        open.handle_terminal(hide, Instant::now());
        assert!(open.side.collapsed() && !open.side.focused() && !view(&open).has_keys());
        assert_eq!(open.program.inputs(), []);
    }

    /// Closes the browser as `way` says: the foot's button, or the key with the keys in the page, the panel or the prompt.
    fn close_by(open: &mut Open, way: &str) -> Option<AppCommand> {
        if way == "button" {
            let at = place(open, "Close browser");
            return click(open, at);
        }
        // The panel is chosen, and the page has no keys yet.
        open.side.set_focused(way == "panel");
        if way == "page" {
            let inside = open.inside();
            click(open, inside);
            assert!(view(open).has_keys());
        }
        open.handle_terminal(Event::Key(key(KeyCode::F(6), KeyModifiers::SHIFT)), Instant::now())
    }

    #[test]
    fn close_ends_the_browser_from_the_button_and_from_anywhere_with_the_key() {
        let key = Event::Key(key(KeyCode::F(6), KeyModifiers::SHIFT));
        for way in ["button", "page", "panel", "prompt"] {
            let Some(mut open) = open() else { return };
            let command = close_by(&mut open, way);
            assert!(matches!(command, Some(AppCommand::CloseBrowser)), "{way}: {command:?}");
            assert!(!view(&open).is_running() && !open.side.focused(), "{way}");
            let shown = screen(&mut open);
            // From the prompt the first screen keeps its width: the panel is a rail there.
            assert!(
                matches!(way, "prompt" | "panel") || shown.contains("The browser is closed"),
                "{way}: {shown}"
            );
            assert!(!shown.contains("Close browser"), "{way}: {shown}");
            // Without a browser the key does nothing.
            assert!(open.handle_terminal(key.clone(), Instant::now()).is_none());
        }
    }

    #[test]
    fn the_mouse_is_the_pages_only_over_it() {
        let Some(mut open) = open() else { return };
        let (at, outside) = (open.inside(), (2, 2));
        assert!(open.mouse_at(MouseEventKind::Moved, at));
        assert!(matches!(open.program.input(), Input::Move(_)));
        assert!(
            open.mouse_at(MouseEventKind::Moved, outside),
            "nobody else wants a move"
        );
        assert!(!open.mouse_at(MouseEventKind::ScrollDown, outside));
        assert_eq!(open.program.inputs(), []);

        // A press whose release never came is let go with the next press, which is the transcript's.
        assert!(open.mouse_at(MouseEventKind::Down(MouseButton::Left), at));
        assert!(!open.mouse_at(MouseEventKind::Down(MouseButton::Left), outside));
        assert!(matches!(open.program.press(), Input::Press(1, ..)));
        assert!(matches!(open.program.press(), Input::Release(1, _)));
        open.side.set_collapsed(true);
        draw(&mut open);
        assert!(
            !open.mouse_at(MouseEventKind::Down(MouseButton::Left), at),
            "the icons are there now"
        );
        let out = String::from_utf8(open.take_kitty_write().unwrap()).unwrap();
        assert!(out.contains("a=d,d=I"), "the picture is gone");
    }

    /// A question of the app over the page has the keys and the mouse, and so has the prompt when no page is on the screen.
    #[test]
    fn a_dialog_or_a_hidden_page_leaves_the_browser_nothing() {
        let Some(mut open) = open() else { return };
        let at = open.inside();
        open.mouse_at(MouseEventKind::Down(MouseButton::Left), at);
        open.mouse_at(MouseEventKind::Up(MouseButton::Left), at);
        let letter = key(KeyCode::Char('x'), KeyModifiers::NONE);
        assert!(open.live_browser_key(letter, Instant::now()));
        assert!(matches!(open.program.press(), Input::Press(..)));
        assert!(matches!(open.program.press(), Input::Release(..)));
        assert_eq!(open.program.press(), Input::Key(0x78, 0));

        let area = std::mem::take(&mut open.side_area);
        assert!(!open.live_browser_key(letter, Instant::now()), "nothing is drawn");
        open.side_area = area;
        let select = crate::dialog::Select::new("Which?", Vec::<crate::dialog::SelectItem>::new());
        let question = (
            crate::dialog::Dialog::Select(select),
            super::super::super::Reply::Pick(Vec::new()),
        );
        open.dialogs.push_back(question);
        assert!(!open.live_browser_key(letter, Instant::now()));
        for kind in [MouseEventKind::Moved, MouseEventKind::Down(MouseButton::Left)] {
            assert!(!open.mouse_at(kind, at));
        }
        assert_eq!(open.program.inputs(), []);
    }

    /// Esc is the page's while the browser has the keys: neither border may offer it as the way back, on a wide screen or
    /// on a narrow one where the tab takes the whole body.
    #[test]
    fn the_way_back_that_is_named_is_the_one_that_works() {
        let Some(mut open) = open() else { return };
        let at = open.inside();
        open.mouse_at(MouseEventKind::Down(MouseButton::Left), at);
        open.mouse_at(MouseEventKind::Up(MouseButton::Left), at);
        for width in [120, 70] {
            let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
            open.app.tick(Instant::now());
            terminal.draw(|frame| open.app.draw(frame)).unwrap();
            let screen = terminal.backend().to_string();
            // The foot has the buttons; the prompt's border names the way back.
            assert!(screen.contains("Close browser"), "{width}:\n{screen}");
            assert!(screen.contains("ctrl+\\ to prompt"), "{width}:\n{screen}");
            assert!(
                !screen.contains("esc to prompt") && !screen.contains("esc back"),
                "{width}:\n{screen}"
            );
        }
        let back = key(KeyCode::Char('\\'), KeyModifiers::CONTROL);
        open.handle_terminal(Event::Key(back), Instant::now());
        draw(&mut open);
        let mut terminal = Terminal::new(TestBackend::new(70, 30)).unwrap();
        terminal.draw(|frame| open.app.draw(frame)).unwrap();
        let screen = terminal.backend().to_string();
        assert!(!screen.contains("ctrl+\\ to prompt"), "{screen}");
    }

    /// Chosen but not yet used, the tab has not taken Esc: the borders offer it, and it works.
    #[test]
    fn a_tab_that_was_only_chosen_still_gives_the_keys_back_with_esc() {
        let Some(mut open) = open() else { return };
        open.side.set_focused(true);
        for width in [120, 70] {
            let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
            open.app.tick(Instant::now());
            terminal.draw(|frame| open.app.draw(frame)).unwrap();
            let screen = terminal.backend().to_string();
            assert!(
                screen.contains("Close browser") && screen.contains("esc to prompt"),
                "{width}:\n{screen}"
            );
            assert!(!screen.contains("ctrl+\\ to prompt"), "{width}:\n{screen}");
        }
        let esc = key(KeyCode::Esc, KeyModifiers::NONE);
        open.handle_terminal(Event::Key(esc), Instant::now());
        assert!(!open.side.focused());
        assert_eq!(open.program.inputs(), [], "the page got no key");
    }

    #[test]
    fn a_panel_over_the_screen_has_the_keys() {
        let Some(mut open) = open() else { return };
        let letter = key(KeyCode::Char('x'), KeyModifiers::NONE);
        let at = open.inside();
        open.mouse_at(MouseEventKind::Down(MouseButton::Left), at);
        open.mouse_at(MouseEventKind::Up(MouseButton::Left), at);
        assert!(matches!(open.program.press(), Input::Press(..)));
        assert!(matches!(open.program.press(), Input::Release(..)));
        assert!(
            open.live_browser_key(letter, Instant::now()),
            "the browser has the keys"
        );
        assert_eq!(open.program.press(), Input::Key(0x78, 0));
        let panel = ModelPanel::new(&CommandData::default(), "");
        open.open_overlay(Overlay::Model(panel));
        assert!(!open.live_browser_key(letter, Instant::now()));
        assert_eq!(open.program.inputs(), []);
    }

    #[test]
    fn a_click_makes_the_agent_wait_and_the_button_lets_it_go_on() {
        let Some(mut open) = open() else { return };
        let at = open.inside();
        open.live_browser_events(&[status(true, None)]);
        open.mouse_at(MouseEventKind::Down(MouseButton::Left), at);
        open.dirty = false;
        assert!(open.live_browser_wants().is_none());
        assert!(open.dirty, "the line under the page changes");
        assert_eq!(open.commands.try_recv().ok(), Some(FeedCommand::TakeOver));
        open.live_browser_events(&[status(false, Some(PauseReason::User))]);
        open.dirty = false;
        assert!(open.browser_key(key(KeyCode::Char('x'), KeyModifiers::CONTROL)));
        open.live_browser_wants();
        assert_eq!(open.commands.try_recv().ok(), Some(FeedCommand::Resume));
        assert!(open.dirty);
        open.dirty = false;
        open.live_browser_wants();
        assert!(open.commands.try_recv().is_err() && !open.dirty, "said once");
    }

    /// A terminal that names only the cell: the page gets the point in its middle.
    #[test]
    fn a_click_lands_in_the_middle_of_its_cell() {
        let Some(mut open) = open() else { return };
        let (column, row) = open.inside();
        let left = (0..column).find(|at| view(&open).wants_mouse(*at, row)).unwrap();
        let top = (0..row).find(|at| view(&open).wants_mouse(column, *at)).unwrap();
        assert!(open.mouse_at(MouseEventKind::Moved, (left + 2, top + 1)));
        let (width, height) = crate::panel::cell::cell_px();
        let middle = (width * 2 + width / 2, height + height / 2);
        let middle = (middle.0.cast_signed(), middle.1.cast_signed());
        assert_eq!(open.program.input(), Input::Move(middle));
    }

    #[test]
    fn a_running_browser_keeps_its_column_while_its_tab_is_the_current_one() {
        let Some(mut open) = open() else { return };
        open.side.set_collapsed(true);
        open.side.set_collapsed(false);
        open.side.set_focused(false);
        assert!(!open.side.asked(), "nobody asked for the column");
        assert!(open.side_wanted());
        open.side.select("todo");
        assert!(!open.side_wanted(), "another tab with nothing to show");
        open.side.select("browser");
        open.browser_request(BrowserRequest::Close);
        assert!(!open.side_wanted());
    }

    #[test]
    fn a_closed_browser_leaves_the_tab() {
        let Some(mut open) = open() else { return };
        open.dirty = false;
        open.browser_request(BrowserRequest::DeskNews);
        assert!(open.dirty && view(&open).is_running());
        open.desk.end();
        wait("the end", || !open.desk.is_alive());
        open.browser_request(BrowserRequest::DeskNews);
        assert!(!view(&open).is_running());
    }
}
