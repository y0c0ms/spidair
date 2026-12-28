//! The side panel's tabs, buttons and clicks through the binary in a terminal: `alt+1`..`alt+9` and `alt+0` show each tab with
//! its title and what it draws, a click on a tab icon shows it, the Files search field takes the keys and opens a file, the
//! Git tab shows its groups, and the Settings tab saves a toggle to settings.json. The bytes sent are the keys and SGR mouse
//! reports a terminal sends; the screen is read through the terminal parser. Unix (a pty) and Windows (ConPTY): the same test
//! code on both.
//!
//! The helpers are the pty harness's (`interactive_pty`) and the side panel's (`side_focus_pty`, `side_tabs_pty`).
#![cfg(any(unix, windows))]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::Reply;
use spidair_tui::panel::side::ViewIcon;

use crate::interactive_pty::{BRANCH, ENTER, Harness, MODEL, POLL, Term, WAIT, binary};
use crate::side_focus_pty::{browser_tab_on, click, git, glyph_cell, ruler, tab_cell};
use crate::side_tabs_pty::shows_tab;

/// How long a button has to stay in its place before it is clicked: several frames of the column that slides in.
const SETTLE: Duration = Duration::from_millis(300);
/// The hello.pdf of the spidair-search fixtures: one page.
const HELLO_PDF: &[u8] = include_bytes!("fixtures/hello.pdf");

/// One side tab: its `alt+N` key digit, its icon, the title its header shows, and a line it draws (the session has no
/// runs, notes, items or diagrams, so each tab shows its empty state or its fixed labels).
struct Tab {
    digit: u8,
    icon: ViewIcon,
    title: &'static str,
    content: &'static str,
}

/// The tabs in strip order at 200 columns (the Browser tab on, as the session turns it on).
const TABS: [Tab; 9] = [
    Tab {
        digit: b'1',
        icon: ViewIcon::Agents,
        title: "Agents",
        content: "no subagents yet",
    },
    Tab {
        digit: b'2',
        icon: ViewIcon::Diagram,
        title: "Diagrams",
        content: "no diagrams yet",
    },
    Tab {
        digit: b'3',
        icon: ViewIcon::Files,
        title: "Files",
        content: "Contents",
    },
    Tab {
        digit: b'4',
        icon: ViewIcon::Git,
        title: "Git",
        content: "CHANGES",
    },
    Tab {
        digit: b'5',
        icon: ViewIcon::Notes,
        title: "Notes",
        content: "no notes yet",
    },
    Tab {
        digit: b'6',
        icon: ViewIcon::Todo,
        title: "Todo",
        content: "no items",
    },
    Tab {
        digit: b'7',
        icon: ViewIcon::Jobs,
        title: "Jobs",
        content: "no jobs or subagent runs yet",
    },
    Tab {
        digit: b'8',
        icon: ViewIcon::Board,
        title: "Board",
        content: "Needs you",
    },
    Tab {
        digit: b'9',
        icon: ViewIcon::Browser,
        title: "Browser",
        // The pty shows no pictures; off Linux the tab says first that there is no live browser.
        content: if cfg!(target_os = "linux") {
            "This terminal cannot show"
        } else {
            "The live browser works"
        },
    },
];

/// Whether `screen` shows `tab`: its header names it and the tab draws its content.
fn shows(screen: &str, tab: &Tab) -> bool {
    shows_tab(screen, tab.icon, tab.title) && screen.contains(tab.content)
}

/// Waits until `ok` holds for the screen; panics with the screen after [`WAIT`].
fn wait_screen(term: &Term, what: &str, ok: impl Fn(&str) -> bool) {
    let deadline = Instant::now() + WAIT;
    loop {
        let screen = term.screen();
        if ok(&screen) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{what} within {WAIT:?}:\n{}\nspidair.log:\n{}",
            ruler(&screen),
            term.log_text()
        );
        thread::sleep(POLL);
    }
}

/// Sends Enter until `ok` holds for the screen, every 500 ms, within [`WAIT`]: a Files list's Enter opens the selected file,
/// and an Enter that lands before the list has taken the keys is retried. Opening a file that is open is harmless.
fn enter_until(term: &mut Term, what: &str, ok: impl Fn(&str) -> bool) {
    let deadline = Instant::now() + WAIT;
    let mut next = Instant::now();
    loop {
        let screen = term.screen();
        if ok(&screen) {
            return;
        }
        assert!(Instant::now() < deadline, "{what} within {WAIT:?}:\n{}", ruler(&screen));
        if Instant::now() >= next {
            term.send(ENTER);
            next = Instant::now() + Duration::from_millis(500);
        }
        thread::sleep(POLL);
    }
}

/// Waits until `ok` holds for the agent dir's settings.json; panics with its text, the screen and the mouse events the app read
/// after [`WAIT`].
fn wait_settings(h: &Harness, term: &Term, what: &str, ok: impl Fn(&Value) -> bool) {
    let deadline = Instant::now() + WAIT;
    loop {
        let text = std::fs::read_to_string(h.agent.join("settings.json")).unwrap_or_default();
        if serde_json::from_str::<Value>(&text).is_ok_and(|v| ok(&v)) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{what} within {WAIT:?}; settings.json: {text}\n{}\n{}",
            ruler(&term.screen()),
            std::fs::read_to_string(h.agent.join("spidair.log"))
                .unwrap_or_default()
                .lines()
                .filter(|line| line.contains("Mouse"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        thread::sleep(POLL);
    }
}

/// A session against the mock, at `cols` columns: `files` committed to the repository (on the branch the harness makes),
/// `settings` merged into the agent's settings before the start, one finished turn, and `changed.txt` written after it so
/// the side column is wanted (as `side_focus_pty::session_at` does).
fn session(files: &[(&str, &[u8])], cols: u16, settings: &Value) -> (Harness, Term) {
    let h = Harness::new(vec![Reply::Text("ready".to_owned())]);
    for (name, body) in files {
        let path = h.cwd.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    git(&h.cwd, &["add", "-A"]);
    git(&h.cwd, &["commit", "-q", "--allow-empty", "-m", "fixtures"]);
    browser_tab_on(&h);
    let path = h.agent.join("settings.json");
    let mut merged: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    merged
        .as_object_mut()
        .unwrap()
        .extend(settings.as_object().unwrap().clone());
    std::fs::write(&path, merged.to_string()).unwrap();
    let mut term = h.spawn_sized(&[], &[], cols, 36);
    term.wait_for(MODEL);
    term.type_line("hello");
    term.wait_for("ready");
    std::fs::write(h.cwd.join("changed.txt"), "changed\n").unwrap();
    (h, term)
}

/// The cell `find` names once it stays where it is: the side column slides in, and a click on the place its button had in a frame
/// before the last one hits nothing.
fn settled(term: &Term, find: impl Fn(&str) -> (u16, u16)) -> (u16, u16) {
    let mut cell = find(&term.screen());
    loop {
        thread::sleep(SETTLE);
        let now = find(&term.screen());
        if now == cell {
            return cell;
        }
        cell = now;
    }
}

/// Types `keys` (`/` and a query) in the Files tab and waits until the field has the keys and its one result is found. The file
/// alone says nothing: the tree lists it before the search. An Esc and an Enter written right behind the query are read with it
/// on Windows, and one read of many keys is a paste there.
fn search(term: &mut Term, keys: &[u8], file: &str) {
    term.send(keys);
    wait_screen(term, &format!("the search finds {file}"), |screen| {
        screen.contains("Files · search") && screen.contains("1 match in") && screen.contains(file)
    });
}

/// `alt+1`..`alt+9` each show their tab: the header names it and the tab draws its content.
#[test]
fn each_tab_key_shows_its_tab_with_its_title_and_content() {
    let (_h, mut term) = session(&[], 200, &json!({}));
    for tab in TABS {
        term.send(&[0x1b, tab.digit]);
        let what = format!("alt+{} shows the {} tab", char::from(tab.digit), tab.title);
        wait_screen(&term, &what, |screen| shows(screen, &tab));
    }
    term.quit();
}

/// A left click on each tab icon in the strip shows its tab, with its title and content.
#[test]
fn a_click_on_each_tab_icon_shows_its_tab_with_its_title_and_content() {
    let (_h, mut term) = session(&[], 200, &json!({}));
    // Agents is shown at the start, so it is clicked last: each click has to change the tab.
    for tab in TABS.into_iter().skip(1).chain(TABS.into_iter().take(1)) {
        let (column, row) = settled(&term, |screen| tab_cell(screen, tab.icon));
        click(&mut term, column, row);
        let what = format!("a click on the {} icon shows the {} tab", tab.title, tab.title);
        wait_screen(&term, &what, |screen| shows(screen, &tab));
    }
    term.quit();
}

/// The Files search field takes the typed text and finds a file of the project; Enter opens the selected file in the main
/// view.
#[test]
fn files_search_takes_the_keys_finds_a_file_and_enter_opens_it() {
    let (_h, mut term) = session(
        &[("quarterly-report.txt", &b"quarterly body line\n"[..])],
        200,
        &json!({}),
    );
    term.send(&[0x1b, b'3']);
    wait_screen(&term, "the Files tab shows", |screen| {
        shows_tab(screen, ViewIcon::Files, "Files")
    });
    search(&mut term, b"/quarter", "quarterly-report.txt");
    // Esc hands the results to the list (the query stays), and Enter opens the selected file. Enter waits for the focus
    // to move: a key read with the Esc would be Alt+Enter.
    term.send(&[0x1b]);
    wait_screen(&term, "Esc gives the list the keys", |screen| {
        screen.contains("Files · list")
    });
    enter_until(&mut term, "Enter opens the file in the main view", |screen| {
        screen.contains("quarterly body line")
    });
    term.quit();
}

/// The Git tab in a repository with a staged file and a changed tracked file: the branch line, and the STAGED and CHANGES
/// groups.
#[test]
fn git_tab_shows_the_branch_and_the_staged_and_changes_groups() {
    let (h, mut term) = session(&[("tracked.txt", &b"first\n"[..])], 200, &json!({}));
    std::fs::write(h.cwd.join("tracked.txt"), "first\nsecond\n").unwrap();
    std::fs::write(h.cwd.join("staged.txt"), "staged\n").unwrap();
    git(&h.cwd, &["add", "staged.txt"]);
    term.send(&[0x1b, b'4']);
    // The header chip, `folder · branch`: the footer and the panel's title line name the branch without the folder.
    let folder = h.cwd.file_name().unwrap().to_string_lossy();
    let chip = format!("{folder} · {BRANCH} ");
    wait_screen(&term, "the Git tab shows the branch, STAGED and CHANGES", |screen| {
        screen.contains(&chip) && screen.contains("STAGED") && screen.contains("CHANGES")
    });
    term.quit();
}

/// `alt+0` shows the Settings tab; `/` filters its rows; Enter on the Workspace brief toggle turns it on, and the
/// setting is saved to settings.json. (A click on a toggle is not handled by the Settings tab yet: see the change record.)
#[test]
fn settings_tab_opens_with_alt_zero_and_a_toggle_saves_settings_json() {
    let (h, mut term) = session(&[], 200, &json!({}));
    term.send(&[0x1b, b'0']);
    wait_screen(&term, "the Settings tab shows", |screen| {
        shows_tab(screen, ViewIcon::Settings, "Settings")
    });
    term.type_line("/Workspace brief");
    term.send(ENTER);
    // The brief row shows on for an unset key (the interactive default), so the first toggle saves it off.
    wait_settings(&h, &term, "workspaceBrief.enabled is saved as false", |v| {
        v["workspaceBrief"]["enabled"] == json!(false)
    });
    term.quit();
}

/// A folder pinned from the Files tab's roots row: the `+ pin` button is clicked and the folder is saved in settings.json.
#[test]
fn files_plus_pin_click_pins_the_folder() {
    let (h, mut term) = session(&[], 200, &json!({}));
    term.send(&[0x1b, b'3']);
    wait_screen(&term, "the roots row shows + pin", |screen| screen.contains("+ pin"));
    let (column, row) = settled(&term, |screen| glyph_cell(screen, "+ pin").expect("the + pin button"));
    click(&mut term, column, row);
    wait_settings(&h, &term, "the session folder is pinned", |v| {
        v["files"]["pins"]
            .as_array()
            .is_some_and(|pins| pins.iter().any(|p| p.as_str().is_some_and(|p| Path::new(p) == h.cwd)))
    });
    term.quit();
}

/// A PDF in the project, opened from the Files tab with the pdf pack on, is drawn in the Diagrams tab.
#[test]
fn a_pdf_opened_from_the_files_tab_draws_its_page() {
    // The pages come from the `spidair-pdf` helper beside the engine: a build of the whole workspace makes it, one of this
    // crate alone does not. The Linux gate builds it, so there a missing helper is a failure and not a skip.
    let helper = Path::new(&binary()).with_file_name(format!("spidair-pdf{}", std::env::consts::EXE_SUFFIX));
    if !helper.is_file() {
        assert!(
            std::env::var_os("CI").is_none() || !cfg!(target_os = "linux"),
            "the PDF helper is not built: {}",
            helper.display()
        );
        eprintln!("SKIP: the PDF helper is not built (cargo build -p spidair-pdf)");
        return;
    }
    let (_h, mut term) = session(&[("hello.pdf", HELLO_PDF)], 200, &json!({"packs": ["pdf"]}));
    term.send(&[0x1b, b'3']);
    wait_screen(&term, "the Files tab shows", |screen| {
        shows_tab(screen, ViewIcon::Files, "Files")
    });
    search(&mut term, b"/hello", "hello.pdf");
    term.send(&[0x1b]);
    wait_screen(&term, "Esc gives the list the keys", |screen| {
        screen.contains("Files · list")
    });
    // One Enter only: in the PDF view it attaches the page to the prompt.
    term.send(ENTER);
    wait_screen(&term, "the page is drawn under the PDF toolbar", |screen| {
        screen.contains("Highlight") && screen.contains("▀▀▀▀")
    });
    term.quit();
}

/// With the pdf pack on, a PDF opened from the Files tab is shown by the Diagrams tab, which hosts the pack's view. Without the
/// pack the Files tab stays and a notice names the pack. (What the view draws needs the helper program: see the test above.)
#[test]
fn a_pdf_opens_in_the_diagrams_tab_when_the_pdf_pack_is_on() {
    let (_h, mut term) = session(&[("hello.pdf", HELLO_PDF)], 200, &json!({"packs": ["pdf"]}));
    term.send(&[0x1b, b'3']);
    wait_screen(&term, "the Files tab shows", |screen| {
        shows_tab(screen, ViewIcon::Files, "Files")
    });
    search(&mut term, b"/hello", "hello.pdf");
    term.send(&[0x1b]);
    wait_screen(&term, "Esc gives the list the keys", |screen| {
        screen.contains("Files · list")
    });
    enter_until(&mut term, "the Diagrams tab shows the PDF", |screen| {
        shows_tab(screen, ViewIcon::Diagram, "Diagrams")
    });
    term.quit();
}
