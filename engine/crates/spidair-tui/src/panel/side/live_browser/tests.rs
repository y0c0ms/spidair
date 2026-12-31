//! The Browser tab without a browser: what it says and what it asks for. The browser itself is tested in `spidair-desk`.

use crossterm::event::{MouseButton, MouseEventKind};
use ratatui::buffer::Buffer;

use super::*;
use crate::prompt_frame::icons::IconMode;
use crate::theme::Theme;

pub(super) const AREA: Rect = Rect {
    x: 0,
    y: 0,
    width: 60,
    height: 20,
};

pub(super) fn with_pictures(kitty: bool) -> LiveBrowser {
    let mut view = LiveBrowser::default();
    let caps = Caps {
        kitty,
        ..Caps::default()
    };
    view.set_image_caps(ImageMode::Auto, caps);
    // The tests are of the tab, on every system.
    view.has_display = true;
    view
}

/// What the tab draws over `area` at `now`.
pub(super) fn buffer_at(view: &mut LiveBrowser, area: Rect, now: Instant) -> Buffer {
    let theme = Theme::default();
    let mut buf = Buffer::empty(area);
    let cx = RenderCtx {
        theme: &theme,
        low_motion: false,
        now,
        icons: IconMode::Unicode,
    };
    view.render(area, &mut buf, &cx);
    buf
}

/// The lines of `buf` that are not empty, without the space around them.
pub(super) fn text_of(buf: &Buffer) -> String {
    let line = |y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>();
    (0..buf.area.height)
        .map(|y| line(y).trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn screen(view: &mut LiveBrowser) -> String {
    text_of(&buffer_at(view, AREA, Instant::now()))
}

fn enter() -> KeyEvent {
    KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
}

#[test]
fn a_tab_with_no_browser_offers_one_and_says_what_it_waits_for() {
    let mut view = with_pictures(true);
    assert!(screen(&mut view).contains("Open the browser"));
    assert!(view.on_key(enter()));
    assert!(view.take_open());
    assert!(!view.take_open(), "asked once");
    assert!(screen(&mut view).contains("The browser starts"));
    view.failed("Xvfb is not installed.".into());
    let text = screen(&mut view);
    assert!(
        text.contains("Xvfb is not installed.") && text.contains("Try again"),
        "{text}"
    );
    view.stopped();
    assert!(screen(&mut view).contains("The browser is closed"));
}

#[test]
fn a_tab_without_a_browser_wakes_nobody() {
    let mut view = with_pictures(true);
    let now = Instant::now();
    buffer_at(&mut view, AREA, now);
    let later = now + Duration::from_secs(60);
    assert!(!view.tick_shown(later, true));
    assert_eq!(view.deadline_shown(later, true), None);
}

#[test]
fn letters_typed_before_the_browser_is_there_do_not_go_to_the_prompt() {
    let mut view = with_pictures(true);
    let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    assert!(view.on_key(key('w')));
    assert!(view.on_key(enter()));
    assert!(view.on_key(key('w')));
    assert!(!view.on_key(key('?')), "the panel lists the keys");
}

#[test]
fn a_click_on_the_button_asks_for_the_browser() {
    let mut view = with_pictures(true);
    screen(&mut view);
    let at = view.button;
    assert!(view.wants_mouse(at.x, at.y) && !view.wants_mouse(0, 0));
    let click = MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: at.x,
        row: at.y,
        modifiers: KeyModifiers::NONE,
    };
    view.mouse(click, (f32::from(at.x), f32::from(at.y)), Instant::now());
    assert!(view.take_open());
}

#[test]
fn a_press_that_lost_its_release_does_not_keep_the_mouse() {
    let mut view = with_pictures(true);
    for over in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Moved] {
        view.held = Some(Button::Left);
        view.release_lost_press(MouseEventKind::Drag(MouseButton::Left));
        assert!(view.wants_mouse(0, 0), "a drag goes on wherever the pointer is");
        view.release_lost_press(over);
        assert!(!view.wants_mouse(0, 0), "{over:?}");
    }
}

#[test]
fn a_terminal_without_pictures_says_so_and_opens_the_page_in_the_computers_browser() {
    let mut view = with_pictures(false);
    let text = screen(&mut view);
    assert!(
        text.contains("cannot show pictures") && text.contains("Nothing is open now"),
        "{text}"
    );
    assert_eq!(view.key_help().len(), 0, "there is nothing to open");
    view.set_url("https://a.example/page".into());
    let text = screen(&mut view);
    assert!(
        text.contains("https://a.example/page") && text.contains("Open the page in my browser"),
        "{text}"
    );
    assert!(view.on_key(enter()));
    assert!(
        !view.take_open(),
        "no browser starts for a terminal that cannot show it"
    );
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::OpenUrl("https://a.example/page".into()))
    );
}

#[test]
fn a_terminal_that_tells_only_the_cell_gets_the_screens_pixel() {
    let mut view = with_pictures(true);
    view.screen_pointer = || None;
    assert_eq!(view.place_in_cell(50, 7), (50.5, 7.5));
    view.screen_pointer = || Some((900, 500));
    // Again at the same pixel: it rested there.
    for _ in 0..3 {
        let (column, row) = view.place_in_cell(50, 7);
        assert!((50.0..51.0).contains(&column) && (7.0..8.0).contains(&row));
    }
}

#[test]
fn a_terminal_with_sixel_only_shows_the_browser_too() {
    let mut view = with_pictures(false);
    let caps = Caps {
        sixel: true,
        ..Caps::default()
    };
    view.set_image_caps(ImageMode::Auto, caps);
    assert!(view.live.is_in_cells());
    assert!(screen(&mut view).contains("Open the browser"));
    view.set_image_caps(ImageMode::Off, caps);
    assert!(screen(&mut view).contains("cannot show pictures"));
    let kitty = Caps { kitty: true, ..caps };
    view.set_image_caps(ImageMode::Auto, kitty);
    assert!(!view.live.is_in_cells(), "its pictures are better");
}

#[test]
fn a_system_without_the_hidden_display_says_so_and_opens_the_page_in_the_computers_browser() {
    let mut view = with_pictures(true);
    view.has_display = false;
    let text = screen(&mut view);
    assert!(
        text.contains("does not work on this system yet") && text.contains("Nothing is open now"),
        "{text}"
    );
    assert!(
        !text.contains("Open the browser") && !text.contains("terminal"),
        "{text}"
    );
    view.set_url("https://a.example/page".into());
    // What a start that cannot work says does not hide it.
    view.failed("the browser view needs Linux".into());
    assert!(screen(&mut view).contains("Open the page in my browser"));
    assert!(view.on_key(enter()));
    assert!(!view.take_open(), "nothing is started that cannot be shown");
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::OpenUrl("https://a.example/page".into()))
    );
}

#[test]
fn an_address_that_is_not_of_the_web_is_not_opened() {
    let mut view = with_pictures(false);
    view.set_url("file:///etc/passwd".into());
    view.on_key(enter());
    assert_eq!(view.take_request(), None);
}

#[test]
fn ctrl_backslash_gives_the_keys_back() {
    let mut view = with_pictures(true);
    view.keys = true;
    assert!(view.modal() && view.takes_quit_keys() && view.takes_alt_digits());
    assert!(view.on_key(KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::CONTROL)));
    assert_eq!(view.take_request(), Some(ViewRequest::GivePromptKeys));
    assert!(!view.modal());
}

#[test]
fn text_is_as_large_as_the_terminals() {
    for (height, scale) in [
        (21, 1.0),
        (29, 1.0),
        (30, 1.5),
        (37, 1.5),
        (38, 2.0),
        (54, 2.0),
        (55, 3.0),
    ] {
        assert!((scale_for((10, height)) - scale).abs() < f32::EPSILON, "{height}");
    }
}

#[test]
fn a_start_counts_its_seconds_and_keeps_being_drawn() {
    let mut view = with_pictures(true);
    let start = Instant::now();
    assert!(!view.tick_shown(start, true));
    assert_eq!(view.deadline_shown(start, true), None, "nothing moves");
    assert_eq!(view.key_help()[0].action, "open the browser");
    view.state = State::Starting(start);
    let at = |view: &mut LiveBrowser, ms: u64| text_of(&buffer_at(view, AREA, start + Duration::from_millis(ms)));
    assert!(at(&mut view, 1999).contains("This takes a moment."));
    assert!(at(&mut view, 2000).contains("Waiting for Chromium, 2 s."));
    assert!(at(&mut view, 7500).contains("Waiting for Chromium, 7 s."));
    assert!(view.tick_shown(start, true) && !view.tick_shown(start, false));
    assert_eq!(
        view.deadline_shown(start, true),
        Some(start + Duration::from_millis(250))
    );
    view.on_key(enter());
    assert!(!view.take_open(), "it starts already");
    view.go_to_address();
    assert!(!view.take_open());
    view.stopped();
    view.go_to_address();
    assert!(view.take_open(), "F6 starts it");
}

#[test]
fn a_card_stands_in_the_middle_with_its_button_under_the_words() {
    let mut view = with_pictures(true);
    let buf = buffer_at(&mut view, AREA, Instant::now());
    let row = |y: u16| (0..AREA.width).map(|x| buf[(x, y)].symbol()).collect::<String>();
    let lines: Vec<(u16, String)> = (0..AREA.height)
        .map(|y| (y, row(y)))
        .filter(|(_, l)| !l.trim().is_empty())
        .collect();
    for (y, line) in &lines {
        let (left, right) = (line.len() - line.trim_start().len(), line.len() - line.trim_end().len());
        assert!(left.abs_diff(right) <= 1, "row {y} is not in the middle: {line:?}");
    }
    let label = lines
        .iter()
        .find(|(_, line)| line.contains("Open the browser"))
        .unwrap();
    // The label has a space on each side, which the button covers too.
    let start = u16::try_from(label.1.find("Open").unwrap()).unwrap() - 1;
    assert_eq!(view.button, Rect::new(start, label.0, 18, 1));
    let rows: Vec<u16> = lines.iter().map(|(y, _)| *y).collect();
    assert_eq!(rows, [4, 6, 7, 9, 10], "a third of the room above it");
    assert!(lines.last().unwrap().1.contains("f6"));

    buffer_at(&mut view, Rect { height: 21, ..AREA }, Instant::now());
    assert_eq!(view.button.y, 9, "the lines of the words count for the middle");
    buffer_at(&mut view, AREA, Instant::now());

    // The same wherever the tab is.
    let there = Rect { x: 7, y: 3, ..AREA };
    let at_home = view.button;
    let moved = buffer_at(&mut view, there, Instant::now());
    assert_eq!(view.button, Rect::new(at_home.x + 7, at_home.y + 3, 18, 1));
    let words: String = (view.button.x..view.button.right())
        .map(|x| moved[(x, view.button.y)].symbol())
        .collect();
    assert_eq!(words, " Open the browser ");

    // A low tab shows what fits, and no button that is not there.
    let low = buffer_at(&mut view, Rect { height: 3, ..AREA }, Instant::now());
    assert!(text_of(&low).contains("A real browser, here"));
    assert_eq!(view.button, Rect::ZERO);
    for tiny in [Rect::new(0, 0, 3, 20), Rect::new(0, 0, 60, 1)] {
        assert_eq!(text_of(&buffer_at(&mut view, tiny, Instant::now())), "", "{tiny}");
    }
    let narrow = buffer_at(&mut view, Rect::new(0, 0, 4, 2), Instant::now());
    assert_ne!(text_of(&narrow), "");
}

#[test]
fn the_agent_can_be_stopped_or_let_go_on_from_the_prompt() {
    let mut view = with_pictures(true);
    assert!(!view.stop_or_go_on());
    view.set_agent(Agent {
        driving: true,
        ..Agent::default()
    });
    assert!(view.stop_or_go_on() && view.take_stop() && !view.take_resume());
    view.set_agent(Agent {
        paused: Some(PauseReason::Stop),
        ..Agent::default()
    });
    assert!(view.stop_or_go_on() && view.take_resume() && !view.take_stop());
}

#[test]
fn a_click_opens_a_closed_browser_although_the_agent_waits() {
    let mut view = with_pictures(true);
    view.set_agent(Agent {
        paused: Some(PauseReason::User),
        ..Agent::default()
    });
    screen(&mut view);
    let event = MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: view.button.x,
        row: view.button.y,
        modifiers: KeyModifiers::NONE,
    };
    view.mouse(event, (0.0, 0.0), Instant::now());
    assert!(view.take_open() && !view.take_resume());
}

#[test]
fn a_closed_browser_takes_no_paste_and_no_command_keys() {
    let mut view = with_pictures(true);
    assert!(!view.on_paste("text"));
    let key = |c, modifiers| KeyEvent::new(KeyCode::Char(c), modifiers);
    assert!(!view.on_key(key('x', KeyModifiers::CONTROL)) && !view.on_key(key('x', KeyModifiers::ALT)));
    assert!(!view.on_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)));
    assert!(!view.is_picture() && !view.takes_quit_keys() && !view.takes_alt_digits());
}

/// A sixel view with a page painted, as the desk would have given it.
fn sixel_page() -> LiveBrowser {
    let mut view = with_pictures(false);
    view.set_image_caps(
        ImageMode::Auto,
        Caps {
            sixel: true,
            ..Caps::default()
        },
    );
    let (area, cell) = (AREA, (2, 4));
    let mut frame = spidair_desk::Frame::new(area.width.into(), area.height.into());
    frame.put(
        frame.whole().unwrap(),
        &[1, 2, 3, 0].repeat(usize::from(area.width) * usize::from(area.height)),
    );
    view.live
        .paint(&frame, frame.whole().unwrap(), area, cell, Instant::now());
    view
}

#[test]
fn a_sixel_picture_taken_off_asks_for_the_whole_screen_once() {
    let mut view = sixel_page();
    assert!(view.live_shown() && !view.take_full_repaint());
    view.take_off();
    assert!(view.take_full_repaint() && !view.take_full_repaint(), "once");
    assert!(view.live.is_empty());
    let mut fresh = with_pictures(false);
    fresh.set_image_caps(
        ImageMode::Auto,
        Caps {
            sixel: true,
            ..Caps::default()
        },
    );
    fresh.take_off();
    assert!(!fresh.take_full_repaint(), "nothing was on the screen");
}

#[test]
fn a_panel_over_a_sixel_page_takes_it_off_and_puts_it_back_whole() {
    let mut view = sixel_page();
    view.set_covered(false);
    assert!(view.live_shown(), "nothing changed");
    view.set_covered(true);
    assert!(view.live_shown(), "the panel can still be drawn over it");
    view.set_covered(false);
    assert!(!view.live_shown(), "it is gone under the panel");
    assert!(view.take_full_repaint(), "the cells it left are written anew");
    let mut kitty = with_pictures(true);
    kitty.set_covered(true);
    kitty.set_covered(false);
    assert!(!kitty.take_full_repaint() && !kitty.covered);
}

/// Text that came fast (a password manager, a drop) is not on the clipboard: it must reach the page as itself.
#[test]
fn the_browser_pastes_by_itself_only_what_is_on_the_shared_clipboard() {
    let pastes = |shared, clipboard, text| LiveBrowser::browser_pastes(shared, clipboard, text);
    assert!(!pastes(true, Some("an old secret"), "hunter2\n"));
    assert!(!pastes(true, None, "hunter2\n"));
    assert!(!pastes(true, Some("hunter2"), "hunter2\n"), "the Enter would be lost");
    assert!(
        pastes(true, Some("two\r\nlines"), "two\nlines"),
        "the terminal's line ends"
    );
    assert!(
        !pastes(false, Some("word"), "word"),
        "its own clipboard is given the text"
    );
}

/// A sixel picture that is no longer where it was leaves its pixels in cells that are blank before and after.
#[test]
fn a_sixel_page_that_shrinks_or_moves_asks_for_the_whole_screen() {
    let frame = spidair_desk::Frame::new(AREA.width.into(), AREA.height.into());
    let whole = frame.whole().unwrap();
    for area in [
        Rect {
            height: AREA.height - 3,
            ..AREA
        },
        Rect { y: AREA.y + 1, ..AREA },
    ] {
        let mut view = sixel_page();
        view.live.paint(&frame, whole, area, (2, 4), Instant::now());
        assert!(view.take_full_repaint(), "{area:?}");
        view.live.paint(&frame, whole, AREA, (2, 4), Instant::now());
    }
    let mut view = sixel_page();
    let larger = Rect {
        height: AREA.height + 3,
        ..AREA
    };
    view.live.paint(&frame, whole, larger, (2, 4), Instant::now());
    assert!(!view.take_full_repaint(), "the new picture covers the old one");
    let mut view = sixel_page();
    buffer_at(&mut view, Rect { height: 1, ..AREA }, Instant::now());
    assert!(view.take_full_repaint() && !view.live_shown(), "no room left for it");
}

/// A repaint of the screen for something else (a graph, a diagram) erases the page: it is painted whole again.
#[test]
fn a_cleared_screen_takes_a_sixel_page_with_it() {
    let mut view = sixel_page();
    view.screen_cleared();
    assert!(!view.live_shown() && view.live.is_empty());
}
