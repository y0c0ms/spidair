//! The Browser tab over a real hidden display, with a small X program in the browser's place. Without `Xvfb` the tests pass.

#![expect(clippy::unwrap_used, reason = "a test fails by panicking")]

use std::ops::{Deref, DerefMut};
use std::path::Path;

use crossterm::event::MouseButton;
use ratatui::buffer::Buffer;
use spidair_testkit::x_program::{Input, XProgram, wait};
use tempfile::TempDir;

use super::tests::{AREA, buffer_at, text_of, with_pictures};
use super::*;

const CTRL: u16 = 4;

/// The tab with the program on its display, drawn once.
struct Tab {
    view: LiveBrowser,
    desk: Arc<Desk>,
    program: XProgram,
    now: Instant,
    _dir: TempDir,
}

impl Deref for Tab {
    type Target = LiveBrowser;
    fn deref(&self) -> &LiveBrowser {
        &self.view
    }
}

impl DerefMut for Tab {
    fn deref_mut(&mut self) -> &mut LiveBrowser {
        &mut self.view
    }
}

fn tab() -> Option<Tab> {
    tab_of(with_pictures(true))
}

fn tab_of(mut view: LiveBrowser) -> Option<Tab> {
    let dir = tempfile::tempdir().unwrap();
    let desk = match Desk::start(dir.path(), (200, 100), Arc::new(|| {})) {
        Ok(desk) => Arc::new(desk),
        Err(spidair_desk::Error::Missing) => return None,
        Err(error) => panic!("{error}"),
    };
    let program = XProgram::open(&desk.browser_env());
    view.started(Arc::clone(&desk));
    let mut tab = Tab {
        view,
        desk,
        program,
        now: Instant::now(),
        _dir: dir,
    };
    let text = text_of(&tab.draw());
    assert!(
        text.contains("The browser runs") && text.contains("Waiting for its first page"),
        "{text}"
    );
    assert!(!tab.live_shown());
    tab.paint_page();
    Some(tab)
}

impl Tab {
    fn draw(&mut self) -> Buffer {
        buffer_at(&mut self.view, AREA, self.now)
    }

    /// The program draws something at the size it has now, and the tab shows it.
    fn paint_page(&mut self) {
        let size = self.given;
        wait("the display's size", || self.desk.size() == size);
        wait("the window's size", || {
            let (_, _, width, height) = self.program.place(None);
            (width, height) == size
        });
        for (step, colour) in (0_i16..).zip([0x00ff_ffff, 0x0020_4060, 0x0060_2040, 0x0040_6020, 0x0011_2233]) {
            self.program.draw(colour, (step * 10, step * 10), size);
        }
        wait("a drawn page", || self.desk.windows().drawn);
        self.draw();
        assert!(self.live_shown());
    }

    fn event(&mut self, kind: MouseEventKind, (x, y): (f32, f32)) {
        self.event_with(kind, (x, y), KeyModifiers::NONE);
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a cell of the test's screen"
    )]
    fn event_with(&mut self, kind: MouseEventKind, (x, y): (f32, f32), modifiers: KeyModifiers) {
        let event = MouseEvent {
            kind,
            column: x as u16,
            row: y as u16,
            modifiers,
        };
        let now = self.now;
        self.mouse(event, (x, y), now);
    }

    /// The pixel in the middle of a cell.
    fn middle(&self, column: i16, row: i16) -> (i16, i16) {
        let (width, height) = (self.cell.0.cast_signed(), self.cell.1.cast_signed());
        (column * width + width / 2, row * height + height / 2)
    }

    fn written(&mut self) -> String {
        String::from_utf8(self.take_kitty_write().unwrap_or_default()).unwrap()
    }
}

fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

#[test]
fn a_page_fills_the_tab_and_leaves_the_terminal_with_it() {
    let Some(mut tab) = tab() else { return };
    assert_eq!(tab.page, AREA);
    assert_eq!(tab.meta(), "shown as a picture");
    assert!(tab.is_picture() && tab.shows_picture());
    assert_eq!(
        tab.desk.size(),
        (AREA.width * tab.cell.0, AREA.height * tab.cell.1),
        "a pixel is a pixel"
    );
    let out = tab.written();
    assert!(
        out.contains("\x1b_Ga=t") && out.contains("\x1b_Ga=p"),
        "a picture and its place"
    );
    assert!(out.contains("\x1b[?1003h"), "the terminal reports every move");
    assert_eq!(tab.written(), "", "written once");
    tab.draw();
    assert_eq!(tab.written(), "", "nothing changed");

    tab.event(MouseEventKind::Moved, (3.5, 2.5));
    tab.hide_images();
    let out = tab.written();
    assert!(out.contains("\x1b_Ga=d,d=I"), "the picture goes");
    assert!(
        out.contains("\x1b[?1003l\x1b[?1002h"),
        "presses and drags are still reported"
    );
    assert!(!tab.shows_picture() && !tab.wants_mouse(3, 2));
    assert_eq!(tab.meta(), "");
    tab.draw();
    assert!(tab.written().contains("\x1b_Ga=t"), "it comes back whole");
}

#[test]
fn the_mouse_goes_to_the_pixel_under_it() {
    let Some(mut tab) = tab() else { return };
    tab.program.inputs();
    let (cw, ch) = (f32::from(tab.cell.0), f32::from(tab.cell.1));
    tab.event(MouseEventKind::Moved, (4.0 + 3.0 / cw, 2.0 + 7.0 / ch));
    let at = (4 * tab.cell.0.cast_signed() + 3, 2 * tab.cell.1.cast_signed() + 7);
    let Input::Move(got) = tab.program.input() else {
        panic!("a move")
    };
    assert!(
        (got.0 - at.0).abs() <= 1 && (got.1 - at.1).abs() <= 1,
        "{got:?} for {at:?}"
    );

    let at = tab.middle(5, 3);
    for (button, number) in [
        (MouseButton::Left, 1),
        (MouseButton::Middle, 2),
        (MouseButton::Right, 3),
    ] {
        tab.event_with(MouseEventKind::Down(button), (5.5, 3.5), KeyModifiers::CONTROL);
        assert_eq!(tab.program.press(), Input::Press(number, at, CTRL));
        assert!(tab.wants_mouse(500, 500), "a held button follows the mouse anywhere");
        tab.event(MouseEventKind::Up(button), (5.5, 3.5));
        assert_eq!(tab.program.press(), Input::Release(number, at));
        assert!(!tab.wants_mouse(500, 500));
    }
    assert!(tab.has_keys(), "a click gives it the keys");

    // A drag that leaves the tab stops at its edge.
    tab.event(MouseEventKind::Down(MouseButton::Left), (5.5, 3.5));
    tab.event(MouseEventKind::Drag(MouseButton::Left), (500.0, 400.0));
    tab.event(MouseEventKind::Up(MouseButton::Left), (500.0, 400.0));
    let (width, height) = tab.given;
    let edge = (width.cast_signed() - 1, height.cast_signed() - 1);
    assert_eq!(tab.program.press(), Input::Press(1, at, 0));
    assert_eq!(tab.program.press(), Input::Release(1, edge));
}

#[test]
fn a_lost_release_lets_the_button_go_on_the_page() {
    let Some(mut tab) = tab() else { return };
    tab.program.inputs();
    let at = tab.middle(5, 3);
    for lose in [
        (|tab: &mut Tab| tab.release_lost_press(MouseEventKind::Moved)) as fn(&mut Tab),
        |tab| tab.lost_focus(),
    ] {
        tab.event(MouseEventKind::Down(MouseButton::Left), (5.5, 3.5));
        assert_eq!(tab.program.press(), Input::Press(1, at, 0));
        lose(&mut tab);
        assert_eq!(tab.program.press(), Input::Release(1, at));
        assert!(!tab.wants_mouse(500, 500));
    }
    assert!(!tab.has_keys());
}

#[test]
fn the_wheel_turns_the_page_a_step_for_three_lines() {
    let Some(mut tab) = tab() else { return };
    tab.program.inputs();
    let at = tab.middle(5, 3);
    for (kind, number) in [
        (MouseEventKind::ScrollUp, 4),
        (MouseEventKind::ScrollDown, 5),
        (MouseEventKind::ScrollLeft, 6),
        (MouseEventKind::ScrollRight, 7),
    ] {
        tab.now += Duration::from_secs(1);
        for _ in 0..3 {
            tab.event(kind, (5.5, 3.5));
        }
        assert_eq!(tab.program.press(), Input::Press(number, at, 0));
        assert_eq!(tab.program.press(), Input::Release(number, at));
    }
    let more = tab.program.inputs();
    assert!(more.iter().all(|input| matches!(input, Input::Move(_))), "{more:?}");
    assert!(!tab.has_keys(), "the wheel alone takes no keys");
}

#[test]
fn every_key_goes_to_the_browser_until_ctrl_backslash() {
    let Some(mut tab) = tab() else { return };
    let none = KeyModifiers::NONE;
    for (code, modifiers, symbol, state) in [
        (KeyCode::Char('x'), none, 0x78, 0),
        (KeyCode::F(5), none, 0xffc2, 0),
        (KeyCode::Enter, none, 0xff0d, 0),
        (KeyCode::Tab, none, 0xff09, 0),
        (KeyCode::Esc, none, 0xff1b, 0),
        (KeyCode::Backspace, none, 0xff08, 0),
        (KeyCode::Delete, none, 0xffff, 0),
        (KeyCode::Insert, none, 0xff63, 0),
        (KeyCode::Home, none, 0xff50, 0),
        (KeyCode::End, none, 0xff57, 0),
        (KeyCode::PageUp, none, 0xff55, 0),
        (KeyCode::PageDown, none, 0xff56, 0),
        (KeyCode::Left, KeyModifiers::ALT, 0xff51, 8),
        (KeyCode::Right, none, 0xff53, 0),
        (KeyCode::Up, none, 0xff52, 0),
        (KeyCode::Down, KeyModifiers::SHIFT, 0xff54, 1),
        (KeyCode::Char('c'), KeyModifiers::CONTROL, 0x63, CTRL),
    ] {
        assert!(tab.on_key(key(code, modifiers)));
        assert_eq!(tab.program.press(), Input::Key(symbol, state), "{code:?}");
    }
    tab.on_key(key(KeyCode::BackTab, none));
    let Input::Key(_, state) = tab.program.press() else {
        panic!("a key")
    };
    assert_eq!(state, 1, "Shift+Tab");
    assert!(
        tab.on_key(key(KeyCode::CapsLock, none)),
        "a key without a use is kept from the prompt"
    );
    assert!(tab.has_keys() && tab.modal());
    assert_eq!(tab.key_help()[0].key, "ctrl+\\");
}

#[test]
fn ctrl_backslash_gives_the_keys_back_and_f6_and_a_paste_go_to_the_page() {
    let Some(mut tab) = tab() else { return };
    let none = KeyModifiers::NONE;
    for back in ['\\', '4'] {
        tab.on_key(key(KeyCode::Char('x'), none));
        assert_eq!(tab.program.press(), Input::Key(0x78, 0));
        assert!(tab.on_key(key(KeyCode::Char(back), KeyModifiers::CONTROL)));
        assert_eq!(tab.take_request(), Some(ViewRequest::GivePromptKeys));
        assert!(!tab.has_keys());
    }
    assert_eq!(tab.key_help()[0].key, "click");
    assert_eq!(tab.program.inputs(), [], "it did not go to the page");

    assert!(tab.on_paste("pasted"));
    assert_eq!(tab.program.press(), Input::Key(0x76, CTRL));
    assert_eq!(tab.program.clipboard("UTF8_STRING").as_deref(), Some(&b"pasted"[..]));

    tab.go_to_address();
    assert_eq!(tab.program.press(), Input::Key(0x6c, CTRL), "Ctrl+L");
    assert!(tab.has_keys() && !tab.take_open());
}

#[test]
fn who_asked_for_the_browser_has_the_keys_in_it() {
    let Some(mut tab) = tab() else { return };
    assert!(!tab.has_keys(), "the agent opened it");
    let desk = Arc::clone(&tab.desk);
    tab.stopped();
    assert!(tab.on_key(key(KeyCode::Enter, KeyModifiers::NONE)) && tab.take_open());
    tab.started(Arc::clone(&desk));
    assert!(tab.has_keys());
    tab.stopped();
    assert!(!tab.has_keys());
    tab.on_key(key(KeyCode::Enter, KeyModifiers::NONE));
    tab.lost_focus();
    tab.started(desk);
    assert!(!tab.has_keys(), "he left the tab meanwhile");
}

#[test]
fn the_agent_waits_for_the_operators_click_key_and_paste() {
    let Some(mut tab) = tab() else { return };
    let driving = Agent {
        driving: true,
        paused: None,
        step: Some("click \"Go\"\x1b[31m".into()),
    };
    for own in [
        (|tab: &mut Tab| tab.event(MouseEventKind::Down(MouseButton::Left), (5.5, 3.5))) as fn(&mut Tab),
        |tab| {
            tab.event(MouseEventKind::Up(MouseButton::Left), (5.5, 3.5));
            tab.on_key(key(KeyCode::Char('x'), KeyModifiers::NONE));
        },
        |tab| {
            tab.on_paste("x");
        },
    ] {
        tab.set_agent(driving.clone());
        assert_eq!(tab.badge(), Badge::Dot);
        tab.event(MouseEventKind::ScrollDown, (5.5, 3.5));
        assert!(!tab.take_stop(), "looking on stops nobody");
        own(&mut tab);
        assert!(tab.take_stop());
        assert!(!tab.take_stop(), "said once");
        assert_eq!(tab.badge(), Badge::None);
    }
    tab.on_key(key(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(!tab.take_stop(), "nobody to stop");
}

#[test]
fn the_line_under_the_page_says_what_the_agent_does_and_lets_it_go_on() {
    let Some(mut tab) = tab() else { return };
    let last = |buffer: &Buffer| text_of(buffer).lines().last().unwrap_or_default().to_owned();
    tab.set_agent(Agent {
        driving: true,
        paused: None,
        step: Some("click \"Go\"\x1b[31m".into()),
    });
    let line = last(&tab.draw());
    assert_eq!(line, "● Agent: click \"Go\"[31m", "without control characters");
    assert_eq!(tab.page.height, AREA.height - 1);
    tab.set_agent(Agent {
        driving: true,
        ..Agent::default()
    });
    assert_eq!(last(&tab.draw()), "● Agent: working");

    tab.set_agent(Agent {
        paused: Some(PauseReason::User),
        ..Agent::default()
    });
    let line = last(&tab.draw());
    assert!(
        line.starts_with("You have the browser, the agent waits.") && line.ends_with("Let it go on"),
        "{line}"
    );
    let button = tab.button;
    let label = "You have the browser, the agent waits. ".len();
    assert_eq!(
        (usize::from(button.x), button.y, button.width, button.height),
        (label, AREA.height - 1, 14, 1),
        "the button is where its words are"
    );
    let click = (f32::from(button.x) + 0.5, f32::from(button.y) + 0.5);
    tab.event(MouseEventKind::Down(MouseButton::Left), click);
    assert!(!tab.take_resume(), "on the release");
    tab.event(MouseEventKind::Up(MouseButton::Left), click);
    assert!(tab.take_resume() && !tab.take_resume() && !tab.take_open());

    tab.set_agent(Agent::default());
    assert_eq!(last(&tab.draw()), "The agent is not using the browser now.");
}

#[test]
fn the_browser_follows_the_columns_size_when_it_rests() {
    let Some(mut tab) = tab() else { return };
    let first = tab.given;
    let start = tab.now;
    let narrow = Rect { width: 40, ..AREA };
    let ms = Duration::from_millis;
    tab.given_at = Some(start);
    buffer_at(&mut tab.view, narrow, start);
    assert!(!tab.tick_shown(start + ms(59), true));
    assert_eq!(tab.given, first, "still moving");
    assert_eq!(tab.deadline_shown(start, true), Some(start + SETTLE));
    assert_eq!(tab.deadline_shown(start, false), None);
    assert!(!tab.tick_shown(start + ms(60), false));
    assert_eq!(tab.given, first, "not on the screen");
    tab.tick_shown(start + ms(60), true);
    let size = (40 * tab.cell.0, AREA.height * tab.cell.1);
    assert_eq!(tab.given, size);
    assert_eq!(tab.deadline_shown(start, true), None);
    wait("the display's size", || tab.desk.size() == size);

    // A few rows less (a notice above the prompt) wait longer.
    let lower = Rect { height: 16, ..narrow };
    let later = start + Duration::from_secs(10);
    buffer_at(&mut tab.view, lower, later);
    tab.tick_shown(later + ms(2999), true);
    assert_eq!(tab.given, size);
    tab.tick_shown(later + ms(3000), true);
    assert_eq!(tab.given, (size.0, 16 * tab.cell.1));

    // They come back: the browser has them at once, or they stay empty.
    let back = later + Duration::from_secs(20);
    buffer_at(&mut tab.view, narrow, back);
    tab.tick_shown(back + SETTLE, true);
    assert_eq!(tab.given, size);

    // More rows are another size, and one that keeps changing is followed now and then.
    let start = start + Duration::from_secs(60);
    tab.given_at = Some(start);
    for step in 0..5_u16 {
        let area = Rect {
            width: 41 + step,
            ..AREA
        };
        let now = start + ms(u64::from(step) * 40);
        buffer_at(&mut tab.view, area, now);
        tab.tick_shown(now, true);
        assert_eq!(tab.given.0, size.0, "{step}");
    }
    let now = start + ms(200);
    buffer_at(&mut tab.view, Rect { width: 47, ..AREA }, now);
    tab.tick_shown(now, true);
    assert_eq!(tab.given.0, 47 * tab.cell.0);
}

#[test]
fn the_tab_in_use_gives_the_browser_its_size_back() {
    let Some(mut tab) = tab() else { return };
    let own = tab.given;
    let none = KeyModifiers::NONE;
    for used in [
        (|tab: &mut Tab| tab.event(MouseEventKind::Moved, (5.5, 3.5))) as fn(&mut Tab),
        |tab| {
            tab.on_key(key(KeyCode::Char('x'), KeyModifiers::NONE));
        },
    ] {
        tab.desk.resize((300, 200));
        wait("the other tab's size", || tab.desk.size() == (300, 200));
        used(&mut tab);
        wait("its own size", || tab.desk.size() == own);
    }
    assert!(tab.on_key(key(KeyCode::Char('x'), none)));
}

#[test]
fn a_copy_in_the_browser_reaches_the_clipboard_without_a_word() {
    let Some(mut tab) = tab() else { return };
    let now = tab.now;
    assert!(tab.news(now));
    assert_eq!(tab.take_request(), None);
    tab.on_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL));
    tab.program.copy("copied", 100);
    let mut request = None;
    wait("the copy", || {
        tab.news(now);
        request = tab.take_request();
        request.is_some()
    });
    assert_eq!(request, Some(ViewRequest::CopyQuietly("copied".into())));
}

#[test]
fn the_pointer_has_the_pages_shape_over_the_page_only() {
    let Some(mut tab) = tab() else { return };
    tab.written();
    let env = tab.desk.browser_env();
    let (_, themes) = env.iter().find(|(name, _)| name == "XCURSOR_PATH").unwrap();
    let file = std::fs::read(Path::new(themes).join("default/cursors/pointer")).unwrap();
    let pixel = u32::from_le_bytes(file[file.len() - 4..].try_into().unwrap());
    tab.event(MouseEventKind::Moved, (5.5, 3.5));
    tab.program.set_pointer(pixel & 0x00ff_ffff);
    wait("the shape", || tab.desk.pointer().name() == "pointer");
    tab.event(MouseEventKind::Moved, (6.5, 3.5));
    assert!(tab.written().ends_with("\x1b]22;pointer\x1b\\"));
    tab.event(MouseEventKind::Moved, (7.5, 3.5));
    assert_eq!(tab.written(), "", "said once");
    tab.mouse_left();
    assert_eq!(tab.written(), "\x1b]22;default\x1b\\");
}

#[test]
fn a_dialog_names_its_keys() {
    let Some(mut tab) = tab() else { return };
    tab.keys = true;
    let dialog = tab.program.dialog();
    wait("the dialog", || tab.desk.windows().dialog);
    let keys: Vec<&str> = tab.key_help().iter().map(|help| help.key).collect();
    assert_eq!(keys, ["esc", "ctrl+\\"]);
    tab.program.close(dialog);
    wait("its end", || !tab.desk.windows().dialog);
    let keys: Vec<&str> = tab.key_help().iter().map(|help| help.key).collect();
    assert_eq!(keys, ["ctrl+\\", "alt+\\", "shift+f6"]);
}

#[test]
fn a_browser_whose_last_window_closed_is_closed() {
    let Some(mut tab) = tab() else { return };
    let now = tab.now;
    tab.news(now);
    assert!(!tab.tick_shown(now + GONE * 9, true), "a window is open");
    tab.program.close_window();
    wait("no window", || tab.desk.windows().browsers == 0);
    tab.news(now);
    tab.news(now + Duration::from_millis(900));
    assert_eq!(tab.deadline_shown(now, true), Some(now + GONE));
    assert!(!tab.tick_shown(now + Duration::from_millis(1499), true));
    assert!(tab.is_running(), "another window may come");
    assert!(tab.tick_shown(now + GONE, true));
    assert!(!tab.is_running());
    assert!(text_of(&tab.draw()).contains("The browser is closed"));
    assert!(!tab.news(now), "nothing is told of it any more");
}

#[test]
fn a_display_that_ended_closes_the_tab_and_a_failed_agent_side_does_not() {
    let Some(mut tab) = tab() else { return };
    let now = tab.now;
    tab.failed("the agent's side is not there".into());
    assert!(tab.is_running());
    tab.desk.end();
    wait("the end", || !tab.desk.is_alive());
    tab.news(now);
    assert!(!tab.is_running() && !tab.live_shown());
}

#[test]
fn a_point_beyond_the_page_is_its_last_pixel() {
    let Some(tab) = tab() else { return };
    let (width, height) = tab.given;
    assert_eq!(tab.pixel((500.0, 400.0)), (width - 1, height - 1));
    assert_eq!(tab.pixel((0.0, 0.0)), (0, 0));
}

#[test]
fn ctrl_v_pastes_what_the_computers_clipboard_has() {
    let Some(mut tab) = tab() else { return };
    let pasted = |tab: &Tab| tab.program.clipboard("UTF8_STRING");
    tab.read_clipboard = || Ok(Some("from the desktop".to_owned()));
    for typed in [
        key(KeyCode::Char('v'), KeyModifiers::NONE),
        key(KeyCode::Char('c'), KeyModifiers::CONTROL),
    ] {
        tab.on_key(typed);
        assert!(matches!(tab.program.press(), Input::Key(..)));
    }
    assert_eq!(pasted(&tab), None, "other keys paste nothing");
    tab.on_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL));
    assert_eq!(tab.program.press(), Input::Key(0x76, CTRL));
    assert_eq!(pasted(&tab).as_deref(), Some(&b"from the desktop"[..]));
    tab.read_clipboard = || Err(std::io::Error::other("no clipboard here"));
    tab.on_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL));
    assert_eq!(tab.program.press(), Input::Key(0x76, CTRL), "the browser has its own");
}

#[test]
fn pictures_turned_off_leave_words_in_the_tab() {
    let Some(mut tab) = tab() else { return };
    tab.hide_images();
    tab.set_image_caps(ImageMode::Off, Caps::default());
    let text = text_of(&tab.draw());
    assert!(text.contains("cannot show pictures"), "{text}");
    assert!(!tab.live_shown());
}

#[test]
fn a_terminal_on_this_computer_gets_the_pixels_by_the_name_of_a_file() {
    let Some(mut tab) = tab() else { return };
    tab.hide_images();
    tab.written();
    tab.set_carrier(Carrier::File);
    tab.draw();
    let out = tab.written();
    assert!(out.contains(",t=t,"), "{}", out.chars().take(200).collect::<String>());
}

/// Another tab that shows the same browser gave it its size: this one takes it back only when it is used.
#[test]
fn a_size_that_was_given_is_not_given_again() {
    let Some(mut tab) = tab() else { return };
    let start = tab.now;
    tab.given_at = Some(start);
    tab.tick_shown(start + Duration::from_secs(10), true);
    assert_eq!(tab.given_at, Some(start));
}

#[test]
fn a_tab_that_was_never_drawn_leaves_the_browser_its_size() {
    let dir = tempfile::tempdir().unwrap();
    let Ok(desk) = Desk::start(dir.path(), (200, 100), Arc::new(|| {})) else {
        return;
    };
    let desk = Arc::new(desk);
    let mut view = with_pictures(true);
    view.started(Arc::clone(&desk));
    assert_eq!(view.title(), "Browser");
    view.on_key(key(KeyCode::Char('x'), KeyModifiers::NONE));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(desk.size(), (200, 100));
}

#[test]
fn a_hidden_tab_reads_nothing_until_it_is_shown_again() {
    let Some(mut tab) = tab() else { return };
    std::thread::sleep(Duration::from_millis(100));
    tab.draw();
    tab.hide_images();
    tab.written();
    let size = tab.given;
    tab.program.draw(0x00ff_0000, (0, 0), size);
    std::thread::sleep(Duration::from_millis(100));
    tab.desk.look(&mut |_, _| panic!("read while nothing of it is shown"));
    tab.draw();
    assert!(tab.live_shown() && tab.written().contains("\x1b_Ga=t"));
    tab.program.draw(0x0000_ff00, (0, 0), size);
    let mut seen = false;
    wait("the next change", || {
        tab.desk.look(&mut |_, _| seen = true);
        seen
    });
}

/// The foot row in a column of `width` cells.
fn foot(tab: &mut Tab, width: u16) -> String {
    let row = Rect::new(0, 0, width, 1);
    let mut buf = Buffer::empty(row);
    assert!(tab.draw_foot(row, &mut buf, &Theme::default()));
    text_of(&buf).trim_end().to_owned()
}

#[test]
fn the_foot_names_hide_and_close_and_drops_the_keys_first() {
    let Some(mut tab) = tab() else { return };
    assert_eq!(
        foot(&mut tab, 70),
        "Hide alt+\\   Close browser shift+f6   click: type in the page"
    );
    assert_eq!(
        foot(&mut tab, 62),
        "Hide alt+\\   Close browser shift+f6   click: type in the page",
        "it just fits"
    );
    assert_eq!(foot(&mut tab, 61), "Hide alt+\\   Close browser shift+f6");
    assert_eq!(foot(&mut tab, 38), "Hide alt+\\   Close browser shift+f6");
    assert_eq!(foot(&mut tab, 36), "Hide   Close browser");
    assert_eq!(foot(&mut tab, 22), "Hide   Close browser");
    tab.keys = true;
    assert!(foot(&mut tab, 70).ends_with("ctrl+\\ to prompt"));
    tab.stopped();
    let row = Rect::new(0, 0, 70, 1);
    assert!(!tab.draw_foot(row, &mut Buffer::empty(row), &Theme::default()));
}

#[test]
fn f6_that_opens_the_browser_goes_to_its_address_bar() {
    let Some(mut tab) = tab() else { return };
    // A restored page has the keys when its window comes up.
    let desk = Arc::clone(&tab.desk);
    tab.stopped();
    tab.go_to_address();
    assert!(tab.take_open());
    let now = tab.now;
    tab.started(desk);
    tab.news(now);
    assert_eq!(tab.program.press(), Input::Key(0x6c, CTRL), "Ctrl+L");
    tab.news(now);
    assert_eq!(tab.program.inputs(), [], "once");
}

/// A terminal with sixel only shows the page in its cells; a panel of the app's over it takes nothing to the terminal.
#[test]
fn a_page_is_painted_in_sixel_and_not_over_a_panel() {
    let mut view = with_pictures(false);
    let caps = Caps {
        sixel: true,
        ..Caps::default()
    };
    view.set_image_caps(ImageMode::Auto, caps);
    let Some(mut tab) = tab_of(view) else { return };
    assert!(tab.written().contains("\x1bP0;1;0q"));
    tab.set_covered(true);
    let size = tab.given;
    tab.program.draw(0x0012_3456, (0, 0), size);
    wait("the change", || tab.desk.windows().drawn);
    std::thread::sleep(Duration::from_millis(100));
    tab.draw();
    assert!(!tab.written().contains("\x1bP0;1;0q"), "the panel is over it");
}
