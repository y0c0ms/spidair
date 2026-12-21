//! Navigation by name (VM-67): `open_view` and the "open \<view\>" phrases switch the side view named, an unknown name
//! lists the names and changes nothing, and Browser is a name only while its tab is on.

use super::App;
use super::view_names::{VIEW_NAMES, resolve_view};
use crate::panel::settings::PanelSettings;
use crate::theme::Theme;

const DEFAULT_IDS: [&str; 9] = [
    "agents", "diagrams", "files", "git", "notes", "todo", "jobs", "inbox", "settings",
];

#[test]
fn vm67_the_built_in_view_names_are_the_side_bar_names() {
    let names: Vec<&str> = VIEW_NAMES.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        [
            "Agents", "Diagrams", "Files", "Git", "Notes", "Todo", "Jobs", "Inbox", "Settings", "Browser"
        ],
        "Inbox, not Board (design open question 22)"
    );
}

#[test]
fn vm67_a_name_resolves_to_its_view_id_case_free() {
    assert_eq!(resolve_view("git", &DEFAULT_IDS), Ok("git"));
    assert_eq!(resolve_view("  Files ", &DEFAULT_IDS), Ok("files"));
    assert_eq!(resolve_view("the inbox", &DEFAULT_IDS), Ok("inbox"));
}

#[test]
fn vm67_an_unknown_name_gives_the_list_of_names() {
    let message = resolve_view("calendar", &DEFAULT_IDS).unwrap_err();
    for name in [
        "Agents", "Diagrams", "Files", "Git", "Notes", "Todo", "Jobs", "Inbox", "Settings",
    ] {
        assert!(message.contains(name), "{message}");
    }
    assert!(
        !message.contains("Browser"),
        "no Browser while its tab is off: {message}"
    );
}

#[test]
fn vm67_browser_is_a_name_only_while_its_tab_is_on() {
    assert!(resolve_view("browser", &DEFAULT_IDS).is_err());
    let with_browser = [DEFAULT_IDS.as_slice(), &["browser"]].concat();
    assert_eq!(resolve_view("browser", &with_browser), Ok("browser"));
}

#[test]
fn vm67_open_view_switches_to_the_named_view() {
    let mut app = App::new(Theme::default());
    let reply = app.open_view_named("git");
    assert!(reply.contains("Git"), "{reply}");
    assert_eq!(app.side().current_id(), Some("git"));
}

#[test]
fn vm67_an_unknown_view_changes_nothing_and_says_the_names() {
    let mut app = App::new(Theme::default());
    let before = app.side().current_id();
    let reply = app.open_view_named("calendar");
    assert!(reply.contains("Agents") && reply.contains("Inbox"), "{reply}");
    assert_eq!(app.side().current_id(), before);
}

#[test]
fn vm67_browser_opens_by_name_only_with_its_tab() {
    let mut off = App::new(Theme::default());
    assert!(
        off.open_view_named("browser").contains("Agents"),
        "the names without Browser"
    );
    let mut on = App::new(Theme::default()).with_panel_settings(PanelSettings::default().with_browser_tab(true));
    assert!(on.open_view_named("browser").contains("Opened Browser"));
    assert_eq!(on.side().current_id(), Some("browser"));
}
