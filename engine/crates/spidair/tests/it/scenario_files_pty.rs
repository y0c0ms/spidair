//! Scenario group 7: the Files tab on a hostile working tree: 50,000 files in one folder, a symlink loop, a directory the
//! user cannot read, and a file whose name holds a newline. The tab must draw, a filter must take keys, and the app must
//! stay up with no panic within the wait bound.
//!
//! Unix only (pseudo-terminals, symlinks, file modes). Slow: 50k files are created and walked (run with the pty group).
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::os::unix::fs::{PermissionsExt, symlink};
use std::thread;
use std::time::{Duration, Instant};

use spidair_tui::panel::side::ViewIcon;

use crate::side_focus_pty::{click, session, tab_cell};

/// Files in the big folder.
const BIG_FILES: usize = 50_000;
/// How long the tab may take to show a row after it is opened.
const TAB_WAIT: Duration = Duration::from_secs(20);

/// Builds the hostile tree under `cwd`.
fn hostile_tree(cwd: &std::path::Path) {
    let big = cwd.join("big");
    std::fs::create_dir_all(&big).unwrap();
    for i in 0..BIG_FILES {
        std::fs::write(big.join(format!("file_{i:05}.txt")), b"").unwrap();
    }
    // A symlink loop: a points at b, b points back at a.
    std::fs::create_dir_all(cwd.join("loop")).unwrap();
    symlink(cwd.join("loop/b"), cwd.join("loop/a")).unwrap();
    symlink(cwd.join("loop/a"), cwd.join("loop/b")).unwrap();
    // A folder with a file in it, locked: unreadable to the app.
    let locked = cwd.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("secret.txt"), b"x").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // A name with a newline in it.
    std::fs::write(cwd.join("bad\nname.txt"), b"newline").unwrap();
}

#[test]
fn the_files_tab_on_a_hostile_tree_draws_and_takes_keys() {
    let (h, mut term) = session();
    hostile_tree(&h.cwd);

    // The Files tab: its glyph on the header, clicked.
    let screen = term.screen();
    let (column, row) = tab_cell(&screen, ViewIcon::Files);
    click(&mut term, column, row);

    let start = Instant::now();
    while !term.screen().contains("changed.txt") {
        assert!(
            start.elapsed() < TAB_WAIT,
            "the Files tab shows no row within {TAB_WAIT:?}:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(100));
    }
    // The tree was read before the hostile folders existed: `r` (reload, on the Files tab) reads it again.
    term.send(b"r");
    let reloaded = Instant::now();
    while !term.screen().contains("big") {
        assert!(
            reloaded.elapsed() < TAB_WAIT,
            "the reloaded tree shows no big folder within {TAB_WAIT:?}:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(100));
    }
    println!("Files tab drew its rows, reloaded after {:?}", start.elapsed());
    assert!(
        term.is_running(),
        "the app exited with the Files tab on:\n{}",
        term.screen()
    );

    // The filter takes the keys: a search for the last of the 50k files, then one that matches nothing.
    term.send(b"/file_49999");
    let searched = Instant::now();
    // With its extension: the typed query in the search row holds the name without it.
    while !term.screen().contains("file_49999.txt") {
        assert!(
            searched.elapsed() < TAB_WAIT,
            "the search finds the last big file within {TAB_WAIT:?}:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(100));
    }
    println!(
        "search over the 50k folder found its last file after {:?}",
        searched.elapsed()
    );
    for _ in 0..40 {
        term.send(b"\x7f");
    }
    term.send(b"/bad");
    term.wait_settled(Duration::from_millis(400));
    assert!(term.is_running(), "the app exited on the filter");
    for _ in 0..40 {
        term.send(b"\x7f");
    }
    term.send(b"/zzz-no-such-file");
    term.wait_settled(Duration::from_millis(400));
    assert!(
        term.is_running(),
        "the app exited on the empty filter:\n{}",
        term.screen()
    );

    assert!(
        !term.raw().contains("panicked"),
        "a panic on the terminal with the Files tab on"
    );
    let log = std::fs::read_to_string(h.agent.join("spidair.log")).unwrap_or_default();
    assert!(!log.contains("panicked"), "a panic in spidair.log:\n{log}");
    term.quit();
    // A folder left at mode 000 would keep the temp dir from being removed.
    std::fs::set_permissions(h.cwd.join("locked"), std::fs::Permissions::from_mode(0o755)).unwrap();
}
