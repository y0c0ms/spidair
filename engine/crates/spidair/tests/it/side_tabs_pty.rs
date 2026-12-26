//! The side panel's tab strip as the operator drives it in a real `spidair` in a pty: every header icon takes one left
//! click (SGR 1006 press and release) and shows its tab; every `alt+N` key shows its tab; and the overflow count `+N` of
//! a narrow column is a click that shows the nearest hidden tab, while the collapse button still collapses.
#![cfg(any(unix, windows))]
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers: a failure should fail the test loudly"
)]

#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use spidair_testkit::mock_anthropic::Reply;
use spidair_tui::panel::side::ViewIcon;
use spidair_tui::panel::side::icons;
use spidair_tui::prompt_frame::icons::IconMode;

#[cfg(unix)]
use crate::interactive_pty::{ENTER, Harness, MODEL};
#[cfg(unix)]
use crate::side_focus_pty::{click, session_at, tab_cell};
use crate::side_focus_pty::{divider, ruler};

/// The tabs in strip order, with the title the header shows for each. The first nine have an `alt+N` key; the Browser
/// tab (opt-in, on in these sessions) is the ninth.
const TABS: [(ViewIcon, &str); 9] = [
    (ViewIcon::Agents, "Agents"),
    (ViewIcon::Diagram, "Diagrams"),
    (ViewIcon::Files, "Files"),
    (ViewIcon::Git, "Git"),
    (ViewIcon::Notes, "Notes"),
    (ViewIcon::Todo, "Todo"),
    (ViewIcon::Jobs, "Jobs"),
    (ViewIcon::Board, "Board"),
    (ViewIcon::Browser, "Browser"),
];

/// Every icon mode, the one the screen draws in is found by what it shows.
const MODES: [IconMode; 3] = [IconMode::Nerd, IconMode::Unicode, IconMode::Ascii];

/// The header row's cells right of the divider (the column's own two columns skipped): the current tab's icon and name
/// are at its left, the strip and the collapse button at its right.
fn header_cells(screen: &str) -> Vec<char> {
    let (row, column) = divider(screen);
    screen
        .lines()
        .nth(usize::from(row))
        .expect("the header row")
        .chars()
        .skip(usize::from(column) + 2)
        .collect()
}

/// Whether the header shows `title` as the current tab: its icon, a space and the name (at this width the strip shows
/// icons only, so the name is the left part's).
pub(crate) fn shows_tab(screen: &str, icon: ViewIcon, title: &str) -> bool {
    let header: String = header_cells(screen).into_iter().collect();
    MODES
        .into_iter()
        .any(|mode| header.contains(&format!("{} {title}", icons::glyph(icon, mode))))
}

/// The column of the header's last collapse button glyph (`»`), the cell a click there collapses.
fn collapse_column(screen: &str) -> u16 {
    let header = header_cells(screen);
    let (_, column) = divider(screen);
    let at = MODES
        .into_iter()
        .filter_map(|mode| {
            let glyph = icons::collapse_glyph(mode).chars().next()?;
            header.iter().rposition(|c| *c == glyph)
        })
        .max()
        .unwrap_or_else(|| panic!("the collapse button is on the header:\n{}", ruler(screen)));
    column + 2 + u16::try_from(at).unwrap()
}

/// Every header icon takes one left click, and the click shows its tab. At 200 columns the column is wide enough for
/// all nine strip cells, so every icon has its own cell on the header row.
#[cfg(unix)]
#[test]
fn each_header_icon_takes_one_left_click_and_its_tab_shows() {
    let (_h, mut term) = session_at(Some(200));
    for (icon, title) in TABS {
        let screen = term.screen();
        let (column, row) = tab_cell(&screen, icon);
        click(&mut term, column, row);
        term.wait_settled(Duration::from_millis(400));
        let screen = term.screen();
        assert!(
            shows_tab(&screen, icon, title),
            "one click on the {title} icon at ({column},{row}) did not show the {title} tab:\n{}",
            ruler(&screen)
        );
    }
    term.quit();
}

/// Each tab's `alt+N` key shows the tab, as its icon's click does.
#[cfg(unix)]
#[test]
fn each_tab_key_alt_n_shows_its_tab() {
    let (_h, mut term) = session_at(Some(200));
    for (n, (icon, title)) in TABS.into_iter().take(9).enumerate() {
        let digit = b'1' + u8::try_from(n).unwrap();
        term.send(&[0x1b, digit]);
        term.wait_settled(Duration::from_millis(400));
        let screen = term.screen();
        assert!(
            shows_tab(&screen, icon, title),
            "alt+{} did not show the {title} tab:\n{}",
            n + 1,
            ruler(&screen)
        );
    }
    term.quit();
}

/// At 100 columns the column holds fewer cells than there are tabs. The session has the Files tab on show, so the strip
/// shows the tabs up to it and a trailing `+N` count; a click on the count shows the nearest hidden tab after it (Git).
/// The collapse button at the header's right still collapses the column.
#[cfg(unix)]
#[test]
fn a_click_on_the_overflow_count_shows_the_nearest_hidden_tab() {
    let (_h, mut term) = session_at(Some(100));
    let screen = term.screen();
    let (row, column) = divider(&screen);
    let header = header_cells(&screen);
    let at = header
        .iter()
        .rposition(|c| *c == '+')
        .unwrap_or_else(|| panic!("the strip shows an overflow count:\n{}", ruler(&screen)));
    click(&mut term, column + 2 + u16::try_from(at).unwrap(), row);
    term.wait_settled(Duration::from_millis(400));
    let screen = term.screen();
    assert!(
        shows_tab(&screen, ViewIcon::Git, "Git"),
        "the count's click shows the Git tab, the first one it hides:\n{}",
        ruler(&screen)
    );
    let button = collapse_column(&screen);
    click(&mut term, button, row);
    term.wait_settled(Duration::from_millis(400));
    let screen = term.screen();
    let expand = MODES.map(icons::expand_glyph);
    assert!(
        expand.iter().any(|g| screen.contains(g)),
        "the collapse button put the column on the rail:\n{}",
        ruler(&screen)
    );
    term.quit();
}

/// Alt+N shows the Agents or the Git tab with the keys, even with the file view open in the main area (the session's
/// `/edit`); Esc gives the keys back, and typed text then lands in the prompt (issue 40, Agents and Git). Tab with a file
/// view open moves between the column and the file, so it is not sent here (the state tests cover Tab).
#[cfg(unix)]
#[test]
fn esc_from_agents_and_git_returns_the_keys_and_typing_lands_in_the_prompt() {
    for (digit, title) in [(b'1', "Agents"), (b'4', "Git")] {
        let (_h, mut term) = session_at(Some(200));
        term.send(&[0x1b, digit]);
        term.wait_settled(Duration::from_millis(400));
        let owner = format!("keys: side panel · {title}");
        assert!(
            term.screen().contains(&owner),
            "alt+{} gives {title} the keys:\n{}",
            char::from(digit),
            term.screen()
        );
        term.send(&[0x1b]);
        term.wait_settled(Duration::from_millis(400));
        assert!(
            !term.screen().contains("keys: side panel"),
            "esc gives {title}'s keys back:\n{}",
            term.screen()
        );
        term.send(b"typed after esc");
        term.wait_settled(Duration::from_millis(400));
        assert!(
            term.screen().contains("typed after esc"),
            "the text after esc lands in the prompt on {title}:\n{}",
            term.screen()
        );
        term.quit();
    }
}

/// A PDF of the Files tab opens in the PDF view when its pack is on in the settings (`spidair ext install pdf`); without it the
/// notice says how to get it.
#[cfg(unix)]
#[test]
fn a_pdf_opens_only_with_its_pack_on() {
    const MISSING: &str = "PDF support is an extension";
    /// The marking tools of the PDF view.
    const TOOLBAR: &str = "Highlight│Pen";
    for on in [true, false] {
        let h = Harness::new(vec![Reply::Text("ready".to_owned())]);
        let mut settings = serde_json::json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        if on {
            settings["packs"] = serde_json::json!(["pdf"]);
        }
        std::fs::write(h.agent.join("settings.json"), settings.to_string()).unwrap();
        std::fs::write(h.cwd.join("report.pdf"), "%PDF-1.4\n").unwrap();
        let mut term = h.spawn_sized(&[], &[], 200, 36);
        term.wait_for(MODEL);
        term.send(b"hello");
        term.send(ENTER);
        term.wait_for("ready");
        term.send(b"\x1b3");
        term.wait_for("report.pdf");
        term.send(b"/report");
        term.wait_settled(Duration::from_millis(400));
        term.send(ENTER);
        term.wait_settled(Duration::from_millis(400));
        let (shown, other) = if on { (TOOLBAR, MISSING) } else { (MISSING, TOOLBAR) };
        term.wait_for(shown);
        let screen = term.screen();
        assert!(!screen.contains(other), "pack on: {on}:\n{}", ruler(&screen));
    }
}
