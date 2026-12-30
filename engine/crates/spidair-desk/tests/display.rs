//! The hidden display with a small X program on it in the browser's place: its pixels, its input, its windows, its clipboard, its
//! pointer, its size and its end. Needs `Xvfb`; without it the tests say so and pass.
#![cfg(target_os = "linux")]
#![expect(clippy::unwrap_used, reason = "a test fails by panicking")]

use std::io::{BufRead as _, BufReader};
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use spidair_desk::{Button, Desk, Error, Key, Mods, Span};
use spidair_testkit::x_program::{Input, XProgram, connect, wait};
use x11rb::connection::Connection as _;

const NONE: Mods = Mods {
    ctrl: false,
    alt: false,
    shift: false,
};
/// The modifiers as a program reads them.
const SHIFT: u16 = 1;
const CTRL: u16 = 4;
const ALT: u16 = 8;

fn start(dir: &Path) -> Option<Desk> {
    match Desk::start(dir, (300, 200), Arc::new(|| {})) {
        Ok(desk) => Some(desk),
        Err(Error::Missing) => {
            eprintln!("skipped: Xvfb is not installed");
            None
        }
        Err(error) => panic!("{error}"),
    }
}

/// A display with the program on it.
fn with_program(dir: &Path) -> Option<(Desk, XProgram)> {
    let desk = start(dir)?;
    let program = XProgram::open(&desk.browser_env());
    wait("window", || desk.windows().browsers == 1);
    Some((desk, program))
}

/// Looks until the pixel at (`x`, `y`) has `colour`, and returns the part that changed.
fn see(desk: &Desk, (x, y): (u32, u32), colour: [u8; 3]) -> Span {
    let mut part: Option<Span> = None;
    wait("colour", || {
        let mut seen = false;
        desk.look(&mut |frame, changed| {
            part = Some(changed);
            seen = frame.row(y, x, 1).get(..3) == Some(&colour[..]);
        });
        seen
    });
    part.unwrap()
}

#[test]
fn the_programs_pixels_come_through_and_only_what_changed() {
    let dir = tempfile::tempdir().unwrap();
    let Some((desk, program)) = with_program(dir.path()) else {
        return;
    };
    assert!(
        connect(&desk.browser_env(), false).is_err(),
        "another program needs the cookie"
    );
    assert_eq!(program.place(None), (0, 0, 300, 200), "it fills the display");

    program.draw(0x00ff_8000, (0, 0), (300, 200));
    see(&desk, (299, 199), [0x00, 0x80, 0xff]);
    assert!(!desk.windows().drawn, "one colour is an empty window");
    program.draw(0x0000_00ff, (10, 20), (7, 5));
    let part = see(&desk, (12, 22), [0xff, 0, 0]);
    let changed = Span {
        x: 10,
        y: 20,
        width: 7,
        height: 5,
    };
    assert_eq!(part, changed);
    desk.look(&mut |_, _| panic!("nothing changed since"));

    program.draw(0x0000_ff00, (30, 40), (20, 20));
    program.draw(0x0012_3456, (100, 140), (20, 20));
    let both = see(&desk, (110, 150), [0x56, 0x34, 0x12]);
    assert!(
        both.x + both.width >= 120 && both.y + both.height >= 160,
        "changes since the last look are put together: {both:?}"
    );
    wait("a drawn window", || desk.windows().drawn);

    program.draw(0x00ff_ffff, (0, 0), (300, 200));
    see(&desk, (110, 150), [0xff, 0xff, 0xff]);
    assert!(desk.windows().drawn, "a page that goes white is still a page");

    desk.redraw();
    let mut whole = None;
    desk.look(&mut |_, changed| whole = Some(changed));
    assert_eq!(
        whole.map(|all| (all.x, all.y, all.width, all.height)),
        Some((0, 0, 300, 200))
    );
}

#[test]
fn a_display_ends_with_its_owner() {
    let dir = tempfile::tempdir().unwrap();
    let Some(desk) = start(dir.path()) else { return };
    let (_, name) = desk.browser_env().swap_remove(0);
    assert!(format!("{desk:?}").starts_with("Desk {"));
    let socket = format!("/tmp/.X11-unix/X{}", name.trim_start_matches(':'));
    // The inode number alone does not name a file: the next socket gets the number that this one gave back. When it was made does.
    let file = || {
        std::fs::metadata(&socket)
            .map(|file| (file.ino(), file.ctime(), file.ctime_nsec()))
            .ok()
    };
    let own = file();
    assert!(own.is_some());
    drop(desk);
    // The number is free now: a display that starts beside this test may take it at once, with a socket of its own.
    assert_ne!(file(), own, "nothing of it stays behind");
}

#[test]
fn the_view_is_called_once_until_it_has_heard() {
    let dir = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&calls);
    let wake = Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    let desk = match Desk::start(dir.path(), (300, 200), wake) {
        Ok(desk) => desk,
        Err(Error::Missing) => return,
        Err(error) => panic!("{error}"),
    };
    let program = XProgram::open(&desk.browser_env());
    program.draw(0x0000_00ff, (0, 0), (9, 9));
    see(&desk, (3, 3), [0xff, 0, 0]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    desk.heard();
    program.draw(0x0000_ff00, (0, 0), (9, 9));
    wait("another call", || calls.load(Ordering::SeqCst) == 2);
    desk.heard();
    desk.end();
    wait("a call at the end", || calls.load(Ordering::SeqCst) == 3);
    assert!(!desk.is_alive());
}

#[test]
fn a_display_nobody_watches_is_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&calls);
    let wake = Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    let desk = match Desk::start(dir.path(), (300, 200), wake) {
        Ok(desk) => desk,
        Err(Error::Missing) => return,
        Err(error) => panic!("{error}"),
    };
    let program = XProgram::open(&desk.browser_env());
    program.draw(0x0000_00ff, (0, 0), (9, 9));
    see(&desk, (3, 3), [0xff, 0, 0]);
    std::thread::sleep(Duration::from_millis(100));
    desk.look(&mut |_, _| {});
    desk.watch(false);
    desk.heard();
    let before = calls.load(Ordering::SeqCst);
    for colour in [0x0000_ff00, 0x00ff_0000] {
        program.draw(colour, (0, 0), (9, 9));
        std::thread::sleep(Duration::from_millis(100));
    }
    desk.look(&mut |_, _| panic!("read although nobody looks"));
    assert_eq!(calls.load(Ordering::SeqCst), before, "nobody was called");
    desk.watch(true);
    see(&desk, (3, 3), [0, 0, 0xff]);
    desk.watch(true);
    desk.look(&mut |_, _| panic!("watched already: nothing to read again"));
    program.draw(0x0000_ff00, (0, 0), (9, 9));
    see(&desk, (3, 3), [0, 0xff, 0]);
}

#[test]
fn the_mouse_reaches_the_program_as_a_real_one() {
    let dir = tempfile::tempdir().unwrap();
    let Some((desk, program)) = with_program(dir.path()) else {
        return;
    };
    desk.point(40, 30);
    assert_eq!(program.input(), Input::Move((40, 30)));
    let ctrl = Mods { ctrl: true, ..NONE };
    for (button, number, mods, state) in [
        (Button::Left, 1, NONE, 0),
        (Button::Middle, 2, ctrl, CTRL),
        (Button::Right, 3, NONE, 0),
    ] {
        desk.button(button, true, mods);
        assert_eq!(program.press(), Input::Press(number, (40, 30), state));
        desk.button(button, false, mods);
        assert_eq!(program.press(), Input::Release(number, (40, 30)));
    }
    // The wheel is buttons 4 to 7: up, down, left, right.
    for ((right, down), number) in [((0, -1), 4), ((0, 1), 5), ((-1, 0), 6), ((1, 0), 7)] {
        desk.wheel(right, down, NONE);
        assert_eq!(program.press(), Input::Press(number, (40, 30), 0));
        assert_eq!(program.press(), Input::Release(number, (40, 30)));
    }
    desk.wheel(0, 3, ctrl);
    let steps = (0..6).map(|_| program.press()).collect::<Vec<_>>();
    let presses = steps.iter().filter(|input| matches!(input, Input::Press(5, _, CTRL)));
    assert_eq!(presses.count(), 3, "{steps:?}");

    desk.button(Button::Left, true, NONE);
    desk.button(Button::Right, true, NONE);
    desk.button(Button::Right, false, NONE);
    let held = (0..3).map(|_| program.press()).collect::<Vec<_>>();
    desk.let_go();
    assert_eq!(program.press(), Input::Release(1, (40, 30)), "after {held:?}");
    desk.let_go();
    desk.point(41, 30);
    assert_eq!(program.input(), Input::Move((41, 30)), "nothing was held any more");
}

#[test]
fn every_key_and_character_reaches_the_program() {
    let dir = tempfile::tempdir().unwrap();
    let Some((desk, program)) = with_program(dir.path()) else {
        return;
    };
    for (typed, symbol) in [
        ('a', 0x61),
        ('A', 0x41),
        ('é', 0xe9),
        ('€', 0x0100_20ac),
        ('日', 0x0100_65e5),
    ] {
        desk.key(Key::Char(typed), NONE);
        let Input::Key(got, _) = program.press() else {
            panic!("a key")
        };
        assert_eq!(got, symbol, "{typed}");
    }
    for (key, symbol) in [
        (Key::F(1), 0xffbe),
        (Key::F(12), 0xffc9),
        (Key::Enter, 0xff0d),
        (Key::Tab, 0xff09),
        (Key::Esc, 0xff1b),
        (Key::Backspace, 0xff08),
        (Key::Delete, 0xffff),
        (Key::Insert, 0xff63),
        (Key::Home, 0xff50),
        (Key::End, 0xff57),
        (Key::PageUp, 0xff55),
        (Key::PageDown, 0xff56),
        (Key::Left, 0xff51),
        (Key::Up, 0xff52),
        (Key::Right, 0xff53),
        (Key::Down, 0xff54),
    ] {
        desk.key(key, NONE);
        assert_eq!(program.press(), Input::Key(symbol, 0), "{key:?}");
    }
    let shift = Mods { shift: true, ..NONE };
    for (key, mods, symbol, state) in [
        // A character says itself whether it needs Shift.
        (Key::Char('a'), shift, 0x61, 0),
        (Key::Char('t'), Mods { ctrl: true, ..shift }, 0x54, CTRL | SHIFT),
        (Key::Char('t'), Mods { alt: true, ..shift }, 0x54, ALT | SHIFT),
        (Key::Left, Mods { alt: true, ..NONE }, 0xff51, ALT),
        (Key::Home, shift, 0xff50, SHIFT),
        (Key::Char('c'), Mods { ctrl: true, ..NONE }, 0x63, CTRL),
    ] {
        desk.key(key, mods);
        let Input::Key(got, held) = program.press() else {
            panic!("a key")
        };
        assert_eq!((got, held), (symbol, state), "{key:?} {got:#x}");
    }
}

#[test]
fn windows_and_dialogs_have_their_place_and_the_newest_has_the_keys() {
    let dir = tempfile::tempdir().unwrap();
    let Some((desk, program)) = with_program(dir.path()) else {
        return;
    };
    wait("keys", || program.focused() == program.window());
    assert!(program.has_state("_NET_WM_STATE_MAXIMIZED_VERT"));
    assert!(!program.has_state("_NET_WM_STATE_FULLSCREEN"));
    program.ask_for_full_screen(true);
    wait("full screen", || program.has_state("_NET_WM_STATE_FULLSCREEN"));
    program.ask_for_full_screen(false);
    wait("its bars again", || !program.has_state("_NET_WM_STATE_FULLSCREEN"));

    for (x, colour) in [
        (0, 0x00ff_ffff),
        (20, 0x0010_2030),
        (40, 0x0030_1020),
        (60, 0x0020_3010),
    ] {
        program.draw(colour, (x, 0), (300, 200));
    }
    wait("a drawn page", || desk.windows().drawn);
    let dialog = program.dialog();
    wait("dialog", || desk.windows().dialog);
    assert_eq!(desk.windows().browsers, 1, "a dialog is no browser window");
    wait("the middle", || program.place(Some(dialog)) == (125, 80, 50, 40));
    wait("the dialog's keys", || program.focused() == dialog);
    desk.resize((400, 300));
    wait("its new place", || program.place(Some(dialog)) == (175, 130, 50, 40));
    program.close(dialog);
    wait("no dialog", || !desk.windows().dialog);
    wait("the keys back", || program.focused() == program.window());

    let dialog = program.dialog();
    wait("another dialog", || desk.windows().dialog);
    assert!(desk.windows().drawn, "the page is still there");
    program.ask_for_size(Some(dialog), 90, 70);
    wait("the size a dialog asks for", || {
        let (_, _, width, height) = program.place(Some(dialog));
        (width, height) == (90, 70)
    });
    program.hide(dialog);
    wait("a hidden dialog gone", || !desk.windows().dialog);

    program.inputs();
    program.ask_for_size(None, 80, 60);
    assert_eq!(program.told_size(), (400, 300), "a refusal says the size it keeps");
    program.draw(0x00ff_0000, (390, 290), (10, 10));
    see(&desk, (395, 295), [0, 0, 0xff]);
    assert_eq!(
        program.place(None),
        (0, 0, 400, 300),
        "a browser window has the display's size"
    );
    program.close_window();
    wait("the last window gone", || desk.windows().browsers == 0);
    assert!(!desk.windows().drawn);
}

#[test]
fn a_window_comes_to_the_front_when_it_asks() {
    let dir = tempfile::tempdir().unwrap();
    let Some((desk, first)) = with_program(dir.path()) else {
        return;
    };
    let second = XProgram::open(&desk.browser_env());
    wait("two windows", || desk.windows().browsers == 2);
    wait("the newest has the keys", || second.focused() == second.window());
    first.ask_the_manager("_SPIDAIR_TEST", [1, 0, 0, 0, 0]);
    first.ask_the_manager("_NET_WM_STATE", [1, 0, 0, 0, 0]);
    first.ask_for_full_screen(true);
    wait("full screen", || first.has_state("_NET_WM_STATE_FULLSCREEN"));
    assert_eq!(first.focused(), second.window(), "other messages do not move it");
    first.ask_the_manager("_NET_ACTIVE_WINDOW", [1, 0, 0, 0, 0]);
    wait("the first in front", || first.focused() == first.window());
    assert_eq!(desk.windows().browsers, 2);
    first.close_window();
    wait("the second again", || second.focused() == second.window());
    assert_eq!(desk.windows().browsers, 1);
}

#[test]
fn a_program_that_never_draws_its_new_size_is_shown_after_a_while() {
    let dir = tempfile::tempdir().unwrap();
    let Some((desk, program)) = with_program(dir.path()) else {
        return;
    };
    for (step, colour) in (0_i16..).zip([0x00ff_ffff, 0x0020_4060, 0x0060_2040, 0x0040_6020, 0x0011_2233]) {
        program.draw(colour, (step * 10, step * 10), (300, 200));
    }
    wait("a drawn page", || desk.windows().drawn);
    desk.resize((400, 300));
    // The program draws nothing more, so nothing else brings the picture.
    wait("the picture of the new size", || {
        let mut width = 0;
        desk.look(&mut |frame, _| width = frame.width());
        width == 400
    });
}

#[test]
fn the_display_takes_another_size_within_its_limits() {
    let dir = tempfile::tempdir().unwrap();
    let Some((desk, program)) = with_program(dir.path()) else {
        return;
    };
    assert_eq!(desk.size(), (300, 200));
    for (asked, given) in [
        ((640, 400), (640, 400)),
        ((5000, 3000), (3840, 2160)),
        ((10, 10), (64, 64)),
        ((301, 200), (301, 200)),
    ] {
        desk.resize(asked);
        wait("new size", || desk.size() == given);
        wait("the window's size", || {
            let (_, _, width, height) = program.place(None);
            (width, height) == given
        });
        assert_eq!(program.refresh_rate(), 60, "{given:?}");
        assert!(program.monitor_sizes() <= 2, "the sizes before are gone");
        // 96 dots an inch, so nothing scales its text.
        let screen = connect(&desk.browser_env(), true).unwrap().setup().roots[0].clone();
        let millimetres = |pixels: u16| u16::try_from(u32::from(pixels) * 254 / 960).unwrap();
        assert_eq!(
            (screen.width_in_millimeters, screen.height_in_millimeters),
            (millimetres(given.0), millimetres(given.1))
        );
    }
}

#[test]
fn the_pointers_shape_is_told_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let Some((desk, program)) = with_program(dir.path()) else {
        return;
    };
    let env = desk.browser_env();
    let (_, themes) = env.iter().find(|(name, _)| name == "XCURSOR_PATH").unwrap();
    let file = std::fs::read(Path::new(themes).join("default/cursors/text")).unwrap();
    let pixel = u32::from_le_bytes(file[file.len() - 4..].try_into().unwrap());
    desk.point(40, 30);
    program.set_pointer(pixel & 0x00ff_ffff);
    wait("pointer", || desk.pointer().name() == "text");
    program.set_pointer(0x00ff_ffff);
    wait("an unknown shape", || desk.pointer().name() == "default");
}

#[test]
fn a_copy_comes_out_only_after_the_operators_own_input() {
    let dir = tempfile::tempdir().unwrap();
    let Some((desk, program)) = with_program(dir.path()) else {
        return;
    };
    let copied = || {
        let mut text = None;
        wait("copy", || {
            text = desk.take_copied();
            text.is_some()
        });
        text.unwrap()
    };
    program.copy("a page wrote this by itself", 1000);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(desk.take_copied(), None);

    desk.key(Key::Char('c'), Mods { ctrl: true, ..NONE });
    program.copy("the operator's", 1000);
    assert_eq!(copied(), "the operator's");
    assert_eq!(desk.take_copied(), None, "given out once");
    desk.button(Button::Left, true, NONE);
    desk.button(Button::Left, false, NONE);
    let long = "a long text ã ".repeat(40);
    program.copy(&long, 100);
    assert_eq!(copied(), long, "in pieces");

    std::thread::sleep(Duration::from_millis(2100));
    program.copy("the page again, later", 1000);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(desk.take_copied(), None);
}

#[test]
fn a_paste_offers_the_text_to_the_program() {
    let dir = tempfile::tempdir().unwrap();
    let Some((desk, program)) = with_program(dir.path()) else {
        return;
    };
    // He typed just before: what he pastes is still no copy of the browser's.
    desk.key(Key::Char('a'), NONE);
    assert_eq!(program.press(), Input::Key(0x61, 0));
    desk.paste("pasted ã".to_owned());
    assert_eq!(program.press(), Input::Key(0x76, CTRL), "Ctrl+V");
    assert_eq!(program.clipboard("UTF8_STRING").as_deref(), Some("pasted ã".as_bytes()));
    assert_eq!(
        program.clipboard("TARGETS").map(|kinds| kinds.len()),
        Some(8),
        "two kinds"
    );
    assert_eq!(program.clipboard("image/png"), None);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(desk.take_copied(), None, "his own text does not come back as a copy");
}

#[test]
fn a_second_viewer_sees_the_same_display() {
    let dir = tempfile::tempdir().unwrap();
    let Some((desk, program)) = with_program(dir.path()) else {
        return;
    };
    program.draw(0x0012_3456, (0, 0), (300, 200));
    see(&desk, (1, 1), [0x56, 0x34, 0x12]);
    let second = Desk::attach(dir.path(), Arc::new(|| {})).unwrap();
    assert_eq!((second.size(), second.windows().browsers), ((300, 200), 1));
    see(&second, (1, 1), [0x56, 0x34, 0x12]);
    second.end();
    drop(second);
    assert!(desk.is_alive(), "the display is the first one's");
    desk.end();
    wait("end", || !desk.is_alive());
    assert!(Desk::attach(dir.path(), Arc::new(|| {})).is_err());
}

/// A server that ends with its test.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

/// The spidair that started a display was killed, and its browser still runs there: the next one looks after the windows.
#[test]
fn a_display_that_was_left_alone_is_taken_over() {
    let dir = tempfile::tempdir().unwrap();
    let cookies = dir.path().join("cookie");
    // An entry for any address, without a name: the length of each field before it.
    let name = b"MIT-MAGIC-COOKIE-1";
    let entry = [&[0xff, 0xff, 0, 0, 0, 0, 0, 18][..], name, &[0, 16], &[7; 16]].concat();
    std::fs::write(&cookies, entry).unwrap();
    let server = Command::new("Xvfb")
        .args([
            "-displayfd",
            "1",
            "-nolisten",
            "tcp",
            "-noreset",
            "-screen",
            "0",
            "320x240x24",
            "-auth",
        ])
        .arg(&cookies)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(server) = server else { return };
    let mut server = Server(server);
    let mut number = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut number)
        .unwrap();
    std::fs::write(
        dir.path().join("display"),
        format!("{}\n{}\n", number.trim(), cookies.display()),
    )
    .unwrap();
    let env = [
        ("DISPLAY".to_owned(), format!(":{}", number.trim())),
        ("XAUTHORITY".to_owned(), cookies.display().to_string()),
    ];
    let program = XProgram::open(&env);
    assert_ne!(program.focused(), program.window(), "nobody gives it the keys");

    let desk = Desk::attach(dir.path(), Arc::new(|| {})).unwrap();
    assert_eq!(desk.windows().browsers, 1);
    wait("keys", || program.focused() == program.window());
    let dialog = program.dialog();
    wait("dialog", || desk.windows().dialog);
    program.close(dialog);
    desk.resize((200, 150));
    wait("its size", || program.place(None) == (0, 0, 200, 150));
    drop(desk);
    assert!(server.0.try_wait().unwrap().is_none(), "it was not started here");
}
