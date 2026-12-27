//! The Browser tab of the built binary, in a pty: a real Chromium on the hidden display, its pictures on the terminal, the
//! operator's keys and wheel in it, and nothing of it left after the app quits. Linux only; without `Xvfb` or a Chromium on
//! `PATH` the test says so and passes.

#![cfg(target_os = "linux")]
#![expect(clippy::unwrap_used, reason = "a test fails by panicking")]

use std::path::Path;
use std::time::{Duration, Instant};

use spidair_testkit::x_program::titles;

use crate::interactive_pty::{Harness, MODEL, PICTURES, Term};
use crate::side_focus_pty::browser_tab_on;

/// A browser's first start on a busy machine.
const START: Duration = Duration::from_secs(90);
const F6: &[u8] = b"\x1b[17~";
const CTRL_L: &[u8] = b"\x0c";
/// Ctrl+\ gives the keys back to the prompt.
const BACK: &[u8] = b"\x1c";
/// One line of the wheel, turned down, over the right side of the screen.
const WHEEL: &[u8] = b"\x1b[<65;140;20M";

/// Whether the programs the tab needs are here.
fn can_run() -> bool {
    let found = |names: &[&str]| {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .any(|dir| names.iter().any(|name| dir.join(name).is_file()))
    };
    found(&["Xvfb"]) && found(&["chromium-browser", "chromium", "google-chrome", "google-chrome-stable"])
}

/// The processes that name a file under `root` on their command line: the display and the browser on it.
fn running(root: &Path) -> Vec<String> {
    let root = root.to_string_lossy();
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let line = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
        let line = String::from_utf8_lossy(&line).replace('\0', " ");
        if line.contains(&*root) {
            found.push(line);
        }
    }
    found
}

fn until(what: &str, term: &Term, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + START;
    while !ready() {
        assert!(
            Instant::now() < end,
            "no {what}:\n{}\nspidair.log:\n{}",
            term.screen(),
            term.log_text()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// How many pictures the terminal was sent so far.
fn pictures(term: &Term) -> usize {
    term.raw().matches("\x1b_Ga=t,").count()
}

#[test]
fn a_real_chromium_is_shown_used_and_gone_with_the_app() {
    if !can_run() {
        eprintln!("skipped: the Browser tab needs Xvfb and Chromium on PATH");
        return;
    }
    let h = Harness::new(vec![]);
    browser_tab_on(&h);
    let root = h.agent.parent().unwrap().to_path_buf();
    let page = h.cwd.join("page.html");
    let text = "<p>words to read</p>".repeat(200);
    std::fs::write(&page, format!("<!doctype html><title>A long page</title>{text}")).unwrap();

    let mut term = h.spawn_sized(&[], &[(PICTURES, "1")], 160, 44);
    term.wait_for(MODEL);
    assert_eq!(running(&root), Vec::<String>::new(), "no browser until it is asked for");
    term.send(F6);
    until("picture", &term, || pictures(&term) > 0);
    let started = running(&root).join("\n");
    assert!(
        started.contains("Xvfb") && started.contains("--user-data-dir="),
        "{started}"
    );
    assert!(
        !started.contains("--headless") && !started.contains("--remote-debugging"),
        "{started}"
    );

    // Ctrl+L is the browser's address bar. What is typed goes to the browser, which then has the page's title.
    let display = std::fs::read_to_string(root.join("home/runtime/spidair-desk/display")).unwrap();
    let mut lines = display.lines();
    let env = [
        ("DISPLAY".to_owned(), format!(":{}", lines.next().unwrap())),
        ("XAUTHORITY".to_owned(), lines.next().unwrap().to_owned()),
    ];
    term.send(CTRL_L);
    std::thread::sleep(Duration::from_millis(500));
    term.send(format!("file://{}", page.display()).as_bytes());
    std::thread::sleep(Duration::from_millis(500));
    term.send(b"\r");
    let mut seen = Vec::new();
    until(&format!("the page; see the titles in {env:?}"), &term, || {
        seen = titles(&env);
        eprintln!("titles {seen:?}");
        seen.iter().any(|title| title.starts_with("A long page"))
    });

    std::thread::sleep(Duration::from_secs(1));
    let before = pictures(&term);
    for _ in 0..4 {
        term.send(WHEEL);
        std::thread::sleep(Duration::from_millis(100));
    }
    until("a picture of the scrolled page", &term, || pictures(&term) > before);

    term.send(BACK);
    std::thread::sleep(Duration::from_millis(300));
    term.quit();
    let end = Instant::now() + Duration::from_secs(10);
    while !running(&root).is_empty() {
        assert!(Instant::now() < end, "still running: {:#?}", running(&root));
        std::thread::sleep(Duration::from_millis(50));
    }
}
