//! The paths of an answer as links, in a real terminal: a click, or alt+l and Enter, does what the path calls for (issue
//! #117). One test for each row of the issue's table, and one for a path that wraps.
//!
//! The agent's answer comes from the mock, the clicks are the bytes a terminal sends, and the screen is read through a
//! terminal parser: what an operator sees.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{ENTER, Harness, MODEL, POLL, Term, WAIT};
use crate::support::mock;

/// How long the screen is left alone before a test says that nothing opened.
const QUIET: Duration = Duration::from_millis(700);
/// What the terminal is sent before underlined text, and how it is asked to report every move of the mouse.
const UNDERLINE: &str = "\x1b[4m";
const MOVES: &str = "\x1b[?1003h";

/// A session in a folder with a few files, after the agent answered `answer`.
fn answered(answer: &str) -> (Harness, Term) {
    let h = Harness::new(vec![Reply::Text(answer.to_owned())]);
    let lines = (1..=90)
        .map(|n| format!("content line {n}\n"))
        .collect::<Vec<_>>()
        .concat();
    write(&h.cwd, "src/net/client.rs", lines.as_bytes());
    write(&h.cwd, "src/net/mod.rs", b"mod client; // net\n");
    write(&h.cwd, "src/ui/mod.rs", b"mod draw; // ui\n");
    write(&h.cwd, "assets/dump.bin", b"\x7fELF\0\0\0");
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("where is it?");
    term.wait_for("End of answer.");
    (h, term)
}

fn write(cwd: &Path, name: &str, text: &[u8]) {
    let path = cwd.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// The first cell of `text` on the screen, counted from 1.
fn cell(term: &Term, text: &str) -> (usize, usize) {
    let screen = term.screen();
    let found = screen.lines().enumerate().find_map(|(row, line)| {
        let at = line.find(text)?;
        Some((line[..at].chars().count() + 1, row + 1))
    });
    found.unwrap_or_else(|| panic!("{text:?} is not on the screen:\n{screen}"))
}

/// Waits until something on the screen is underlined, which only a link is here.
fn wait_for_link(term: &Term) {
    term.wait_for_raw(UNDERLINE);
}

fn click(term: &mut Term, (column, row): (usize, usize)) {
    term.send(format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m").as_bytes());
}

/// Clicks on `link` until `shows` is on the screen: the link is one as soon as its path was looked up, a moment after the
/// answer is drawn.
fn click_until(term: &mut Term, link: &str, shows: &str) {
    wait_for_link(term);
    let at = cell(term, link);
    let begun = Instant::now();
    while !term.screen().contains(shows) {
        assert!(
            begun.elapsed() < WAIT,
            "no {shows:?} after a click on {link:?}:\n{}",
            term.screen()
        );
        if term.screen().contains(link) && !term.screen().contains("content line") {
            click(term, at);
        }
        thread::sleep(POLL * 15);
    }
}

#[test]
fn a_file_opens_in_the_main_view_and_is_selected_in_the_files_tab() {
    let (_h, mut term) = answered("The retry is in `src/net/client.rs`.\n\nEnd of answer.");
    click_until(&mut term, "src/net/client.rs", "content line 1");
    // The tree is open down to the file: its neighbour shows.
    term.wait_for("mod.rs");
    term.quit();
}

#[test]
fn a_file_that_cannot_be_shown_is_selected_and_the_reason_is_said() {
    let (_h, mut term) = answered("The dump is assets/dump.bin.\n\nEnd of answer.");
    click_until(
        &mut term,
        "assets/dump.bin",
        "Not shown: dump.bin: a binary file, not text",
    );
    // Its row in the tree: the name alone behind its glyph.
    let row = |screen: &str| screen.lines().any(|line| line.trim_end().ends_with(" dump.bin"));
    let begun = Instant::now();
    while !row(&term.screen()) {
        assert!(
            begun.elapsed() < WAIT,
            "the file is not in the tree:\n{}",
            term.screen()
        );
        thread::sleep(POLL);
    }
    assert!(
        term.screen().contains("End of answer."),
        "the answer stays:\n{}",
        term.screen()
    );
    term.quit();
}

#[test]
fn a_folder_opens_in_the_files_tab() {
    let (_h, mut term) = answered("Everything is below src/net/ now.\n\nEnd of answer.");
    click_until(&mut term, "src/net/", "client.rs");
    assert!(
        term.screen().contains("End of answer."),
        "the answer stays:\n{}",
        term.screen()
    );
    term.quit();
}

#[test]
fn a_path_with_a_line_opens_at_that_line() {
    for link in ["src/net/client.rs:42", "src/net/client.rs#L42"] {
        let (_h, mut term) = answered(&format!("See {link} for it.\n\nEnd of answer."));
        click_until(&mut term, link, "content line 42");
        term.quit();
    }
}

#[test]
fn a_part_of_one_path_opens_it() {
    let (_h, mut term) = answered("Look at net/client.rs again.\n\nEnd of answer.");
    click_until(&mut term, "net/client.rs", "content line 1");
    term.quit();
}

#[test]
fn a_part_of_several_paths_searches_for_them() {
    let (_h, mut term) = answered("Each has a mod.rs file.\n\nEnd of answer.");
    click_until(&mut term, "mod.rs", "2 matches");
    let screen = term.screen();
    assert!(
        screen.contains("src/net/") && screen.contains("src/ui/"),
        "both are listed:\n{screen}"
    );
    term.quit();
}

/// Words with a slash, versions, and paths that are not there stay text: no click on them opens anything.
#[test]
fn what_is_not_there_is_no_link() {
    let (_h, mut term) = answered("Use and/or version 0.2.13 of src/net/server.rs.\n\nEnd of answer.");
    for text in ["and/or", "0.2.13", "src/net/server.rs"] {
        let at = cell(&term, text);
        click(&mut term, at);
    }
    term.wait_settled(QUIET);
    let screen = term.screen();
    assert!(
        screen.contains("End of answer.") && !screen.contains("server.rs  "),
        "{screen}"
    );
    assert!(!term.raw().contains(UNDERLINE), "there is a link");
    term.quit();
}

/// A path with spaces and accents that wraps over rows of the screen is one link on all of them.
#[test]
fn a_wrapped_path_with_spaces_and_accents_is_one_link() {
    let h = Harness::new(vec![]);
    let name = "Os Meus Documentos/uma pasta com um nome muito comprido/relatório final de dezembro.txt";
    write(&h.cwd, name, "content line of the report\n".as_bytes());
    let full = h.cwd.join(name);
    let answer = format!("It is `{}`.\n\nEnd of answer.", full.display());
    let _mock = h.route(move |_| mock::Reply::Text(answer.clone()));
    let mut term = h.spawn_sized(&[], &[], 78, 36);
    term.wait_for(MODEL);
    term.type_line("where is it?");
    term.wait_for("End of answer.");
    wait_for_link(&term);
    let (_, first) = cell(&term, "It is ");
    let (_, last) = cell(&term, "dezembro.txt");
    assert!(first < last, "it wraps:\n{}", term.screen());
    let at = cell(&term, "dezembro.txt");
    click(&mut term, at);
    term.wait_for("content line of the report");
    term.quit();
}

#[test]
fn the_keys_step_to_a_link_and_open_it() {
    let (_h, mut term) = answered("First src/net/client.rs then src/ui/mod.rs here.\n\nEnd of answer.");
    wait_for_link(&term);
    term.send(b"\x1bl");
    term.wait_for("link 2/2");
    term.wait_for("open src/ui/mod.rs");
    term.send(b"\x1bl");
    term.wait_for("link 1/2");
    term.send(ENTER);
    term.wait_for("content line 1");
    term.quit();
}

#[test]
fn a_drag_over_a_link_copies_and_opens_nothing() {
    let (_h, mut term) = answered("The retry is in src/net/client.rs.\n\nEnd of answer.");
    wait_for_link(&term);
    let (column, row) = cell(&term, "src/net/client.rs");
    let to = column + 6;
    let drag = format!("\x1b[<0;{column};{row}M\x1b[<32;{to};{row}M\x1b[<0;{to};{row}m");
    term.send(drag.as_bytes());
    // `src/net` as OSC 52 writes it.
    term.wait_for_raw("\x1b]52;c;c3JjL25ldA==");
    term.wait_settled(QUIET);
    let screen = term.screen();
    assert!(
        screen.contains("End of answer.") && !screen.contains("content line"),
        "{screen}"
    );
    term.quit();
}

/// With `panel.linkHover` the pointer lights a link and the prompt's frame says where it leads; a link outside the project with
/// its full path. By default the terminal is not asked for the moves of the mouse.
#[test]
fn the_pointer_on_a_link_says_where_it_leads() {
    let outside = tempfile::tempdir().unwrap();
    let note = outside.path().join("note.txt");
    fs::write(&note, "content line outside\n").unwrap();
    let answer = format!("The note is {}.\n\nEnd of answer.", note.display());
    let (_h, mut term) = answered(&answer);
    wait_for_link(&term);
    assert!(!term.raw().contains(MOVES), "asked for without the setting");
    term.quit();

    let h = Harness::new(vec![Reply::Text(answer)]);
    let settings = h.agent.join("settings.json");
    let mut json: serde_json::Value = serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    json["panel"] = serde_json::json!({ "linkHover": true });
    fs::write(&settings, json.to_string()).unwrap();
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("where is it?");
    term.wait_for("End of answer.");
    term.wait_for_raw(MOVES);
    let (column, row) = cell(&term, &note.display().to_string());
    term.send(format!("\x1b[<35;{column};{row}M").as_bytes());
    term.wait_for("click opens");
    term.wait_for(&format!("open {}", note.display()));
    click(&mut term, (column, row));
    term.wait_for("content line outside");
    term.quit();
}
