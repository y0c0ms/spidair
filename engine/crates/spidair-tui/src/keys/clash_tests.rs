//! spidair runs inside `sesync view`, so a key the viewer takes from a session never reaches spidair. These tests hold
//! spidair's keys against sesync's list (`tests/data/sesync-view-keys.txt`), and keep the list sesync checks itself
//! against (`tests/data/spidair-keys.txt`, copied to sesync as `sesync/tests/data/spidair-keys.txt`).

use std::collections::BTreeSet;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{Chord, PANEL, TABLE};
use crate::component::{Component, Handled};
use crate::editor::Editor;

/// The keys matched in place rather than through [`TABLE`] or [`PANEL`]: the editor, the pickers, the dialogs, the
/// edit pane. A new one is added here.
const FIXED: &[&str] = &[
    // Anywhere.
    "enter",
    "escape",
    "tab",
    "shift+tab",
    "ctrl+c",
    "ctrl+n",
    "f6",
    "alt+0",
    "alt+1",
    "alt+2",
    "alt+3",
    "alt+4",
    "alt+5",
    "alt+6",
    "alt+7",
    "alt+8",
    "alt+9",
    "alt+\\",
    // The prompt editor.
    "ctrl+a",
    "ctrl+b",
    "ctrl+d",
    "ctrl+e",
    "ctrl+j",
    "ctrl+k",
    "ctrl+u",
    "ctrl+w",
    "ctrl+y",
    "ctrl+z",
    "ctrl+-",
    "ctrl+7",
    "alt+b",
    "alt+d",
    "alt+f",
    "ctrl+left",
    "ctrl+right",
    "ctrl+backspace",
    "alt+left",
    "alt+right",
    "alt+backspace",
    "shift+enter",
    "alt+enter",
    // Pickers and dialogs (resume, model, login, git commit, select).
    "ctrl+r",
    "ctrl+x",
    "ctrl+p",
    "alt+a",
    "alt+s",
    "ctrl+enter",
    // The edit pane.
    "ctrl+s",
    "ctrl+t",
];

fn canonical(id: &str) -> String {
    Chord::parse(id)
        .and_then(Chord::id)
        .unwrap_or_else(|| panic!("not a key id: {id}"))
        // The chord grammar spells the space bar as the character; the lists say `space`.
        .replace(' ', "space")
}

/// Every key spidair binds by default.
fn bound() -> BTreeSet<String> {
    let table = TABLE.iter().flat_map(|row| row.keys);
    let panel = PANEL.iter().flat_map(|row| row.keys);
    table.chain(panel).chain(FIXED).map(|id| canonical(id)).collect()
}

/// The chords of a key list: one a line, then a tab and a note. `#` starts a comment.
fn chords(list: &str) -> Vec<&str> {
    list.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').next().unwrap_or(line))
        .collect()
}

#[test]
fn every_ctrl_and_alt_letter_the_editor_takes_is_listed() {
    let bound = bound();
    for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
        for c in ('a'..='z').chain(['-', '7']) {
            let mut editor = Editor::new();
            editor.set_text("one two\nthree");
            let key = KeyEvent::new(KeyCode::Char(c), modifiers);
            if editor.handle_key(key) == Handled::Consumed {
                let id = Chord::of(key).id().expect("a typed chord has an id");
                assert!(bound.contains(&id), "the editor takes {id}: add it to FIXED");
            }
        }
    }
}

#[test]
fn spidair_keys_list_is_current() {
    let listed = chords(include_str!("../../tests/data/spidair-keys.txt"));
    let bound = bound();
    assert_eq!(
        listed,
        bound.iter().map(String::as_str).collect::<Vec<_>>(),
        "write these to tests/data/spidair-keys.txt and copy it to sesync"
    );
}

#[test]
fn spidair_keys_clash_with_sesync_view_only_by_a_written_exception() {
    const EXCEPTIONS: [(&str, &str); 2] = [
        (
            "ctrl+v",
            "sesync view pastes this computer's clipboard into the session, which is what spidair does with it",
        ),
        (
            "escape",
            "sesync view takes it only while a file is on its way or something is dragged",
        ),
    ];
    let view = chords(include_str!("../../tests/data/sesync-view-keys.txt"));
    let bound = bound();
    for key in &view {
        let excused = EXCEPTIONS.iter().any(|(k, _)| k == key);
        assert!(
            excused || !bound.contains(&canonical(key)),
            "spidair binds {key}, which `sesync view` takes from a session"
        );
    }
    for (key, _) in EXCEPTIONS {
        assert!(
            view.contains(&key) && bound.contains(key),
            "the exception for {key} is no longer needed"
        );
    }
}
