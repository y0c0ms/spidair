//! The key table and the user's `keybindings.json`: Pi's defaults, overrides (valid, invalid, unknown action), and what
//! a key event resolves to.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use spidair_tui::keys::{Action, Keymap, TABLE};

fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, mods)
}

const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const NO_NOTICES: &[String] = &[];

#[test]
fn defaults_are_pis_keys() {
    let keymap = Keymap::defaults();
    let cases = [
        (key(KeyCode::Esc, KeyModifiers::NONE), Action::Interrupt),
        (key(KeyCode::Char('c'), CTRL), Action::Clear),
        (key(KeyCode::Char('d'), CTRL), Action::Exit),
        (key(KeyCode::Char('p'), CTRL), Action::CycleForward),
        (
            key(KeyCode::Char('P'), CTRL | KeyModifiers::SHIFT),
            Action::CycleBackward,
        ),
        (key(KeyCode::Char('l'), CTRL), Action::SelectModel),
        (key(KeyCode::Char('o'), CTRL), Action::ToolsExpand),
        (key(KeyCode::Char('t'), CTRL), Action::ThinkingToggle),
        (key(KeyCode::Char('g'), CTRL), Action::EditorExternal),
        (key(KeyCode::Enter, KeyModifiers::ALT), Action::FollowUp),
        (key(KeyCode::PageUp, KeyModifiers::NONE), Action::PageUp),
        (key(KeyCode::PageDown, KeyModifiers::NONE), Action::PageDown),
        (key(KeyCode::End, CTRL), Action::ScrollEnd),
    ];
    for (event, action) in cases {
        assert_eq!(keymap.action(event), Some(action), "{event:?}");
    }
    assert_eq!(keymap.action(key(KeyCode::Char('x'), KeyModifiers::NONE)), None);
    assert_eq!(keymap.notices(), NO_NOTICES);
}

#[test]
fn every_row_resolves_to_its_own_action() {
    let keymap = Keymap::defaults();
    for row in TABLE {
        for id in row.keys {
            assert_eq!(keymap.action(event_for(id)), Some(row.action), "{} via {id}", row.name);
        }
    }
}

/// The key event a key id stands for (what a terminal reports for it).
fn event_for(id: &str) -> KeyEvent {
    let parts: Vec<&str> = id.split('+').collect();
    let Some((base, mods)) = parts.split_last() else {
        panic!("a key id")
    };
    let mut modifiers = KeyModifiers::NONE;
    for m in mods {
        modifiers |= match *m {
            "ctrl" => KeyModifiers::CONTROL,
            "shift" => KeyModifiers::SHIFT,
            "alt" => KeyModifiers::ALT,
            other => panic!("modifier {other}"),
        };
    }
    let code = match *base {
        "escape" => KeyCode::Esc,
        "enter" => KeyCode::Enter,
        "pageUp" => KeyCode::PageUp,
        "pageDown" => KeyCode::PageDown,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "end" => KeyCode::End,
        "tab" => KeyCode::Tab,
        // `f1`…`f12`
        c if c.len() > 1 && c.starts_with('f') => match c[1..].parse::<u8>() {
            Ok(n) => KeyCode::F(n),
            Err(e) => panic!("an F-key number: {e}"),
        },
        c => match c.chars().next() {
            Some(ch) => KeyCode::Char(ch),
            None => panic!("a letter"),
        },
    };
    KeyEvent::new(code, modifiers)
}

#[test]
fn a_file_overrides_the_keys_of_its_actions_only() {
    let keymap = Keymap::from_json(r#"{ "app.tools.expand": "ctrl+x", "app.thinking.toggle": ["alt+t", "f5"] }"#);
    assert_eq!(keymap.action(key(KeyCode::Char('x'), CTRL)), Some(Action::ToolsExpand));
    assert_eq!(
        keymap.action(key(KeyCode::Char('o'), CTRL)),
        None,
        "the default is replaced"
    );
    assert_eq!(
        keymap.action(key(KeyCode::Char('t'), KeyModifiers::ALT)),
        Some(Action::ThinkingToggle)
    );
    assert_eq!(
        keymap.action(key(KeyCode::F(5), KeyModifiers::NONE)),
        Some(Action::ThinkingToggle)
    );
    assert_eq!(keymap.action(key(KeyCode::Char('t'), CTRL)), None);
    assert_eq!(
        keymap.action(key(KeyCode::Char('c'), CTRL)),
        Some(Action::Clear),
        "untouched"
    );
    assert_eq!(keymap.notices(), NO_NOTICES);
}

#[test]
fn an_empty_list_unbinds_the_action() {
    let keymap = Keymap::from_json(r#"{ "app.clear": [] }"#);
    assert_eq!(keymap.action(key(KeyCode::Char('c'), CTRL)), None);
    assert_eq!(keymap.notices(), NO_NOTICES);
}

#[test]
fn invalid_entries_are_ignored_with_a_notice_and_keep_the_defaults() {
    let text = r#"{
        "$schema": "ignored, not a notice",
        "app.tools.expand": "ctrl+cc",
        "app.thinking.toggle": ["ctrl+t", "hyper+t"],
        "app.clear": 3,
        "app.nope": "ctrl+x",
        "app.exit": "ctrl+shift+shift+d"
    }"#;
    let keymap = Keymap::from_json(text);
    let notices = keymap.notices();
    assert_eq!(notices.len(), 5, "{notices:?}");
    let mentions = |what: &str| notices.iter().filter(|n| n.contains(what)).count();
    assert_eq!(mentions("app.tools.expand: invalid key id \"ctrl+cc\""), 1);
    assert_eq!(mentions("app.thinking.toggle: invalid key id \"hyper+t\""), 1);
    assert_eq!(mentions("app.clear: expected a key id"), 1);
    assert_eq!(mentions("unknown action app.nope"), 1);
    assert_eq!(mentions("app.exit: invalid key id"), 1);
    // Each ignored entry keeps its defaults, including the one whose list had a valid id.
    assert_eq!(keymap.action(key(KeyCode::Char('o'), CTRL)), Some(Action::ToolsExpand));
    assert_eq!(
        keymap.action(key(KeyCode::Char('t'), CTRL)),
        Some(Action::ThinkingToggle)
    );
    assert_eq!(keymap.action(key(KeyCode::Char('c'), CTRL)), Some(Action::Clear));
    assert_eq!(keymap.action(key(KeyCode::Char('d'), CTRL)), Some(Action::Exit));
}

#[test]
fn a_file_that_is_not_an_object_or_not_json_changes_nothing() {
    let not_object = Keymap::from_json(r#"["ctrl+x"]"#);
    assert_eq!(not_object.notices().len(), 1);
    assert_eq!(
        not_object.action(key(KeyCode::Char('o'), CTRL)),
        Some(Action::ToolsExpand)
    );
    let broken = Keymap::from_json("{ not json");
    assert!(broken.notices()[0].contains("not valid JSON"), "{:?}", broken.notices());
    assert_eq!(broken.action(key(KeyCode::Char('o'), CTRL)), Some(Action::ToolsExpand));
}

#[test]
fn a_byte_order_mark_is_skipped() {
    let keymap = Keymap::from_json("\u{feff}{\"app.tools.expand\": \"ctrl+x\"}");
    assert_eq!(keymap.notices(), NO_NOTICES);
    assert_eq!(keymap.action(key(KeyCode::Char('x'), CTRL)), Some(Action::ToolsExpand));
}

#[test]
fn load_reads_the_file_in_the_agent_dir_and_missing_means_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keybindings.json");
    let missing = Keymap::load(&path);
    assert_eq!(missing, Keymap::defaults());

    std::fs::write(&path, r#"{ "app.tools.expand": "ctrl+x" }"#).unwrap();
    let loaded = Keymap::load(&path);
    assert_eq!(loaded.action(key(KeyCode::Char('x'), CTRL)), Some(Action::ToolsExpand));
    assert_eq!(loaded.notices(), NO_NOTICES);

    // A directory where the file should be cannot be read: defaults, and a notice.
    let unreadable = Keymap::load(dir.path());
    assert_eq!(
        unreadable.action(key(KeyCode::Char('o'), CTRL)),
        Some(Action::ToolsExpand)
    );
    assert!(unreadable.notices()[0].starts_with("keybindings.json not read"));
}
