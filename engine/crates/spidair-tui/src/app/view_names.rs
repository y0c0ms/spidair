//! The side views by name (VM-67): the names the side bar shows and the view each one opens. Used by the `open_view`
//! tool and by the "open \<view\>" voice phrases, so both answer with the same names.

/// The side views the name opens, in side-bar order: the name the side bar shows, and the view id. Browser is listed
/// last and resolves only while its tab is on (see [`resolve_view`]).
pub const VIEW_NAMES: &[(&str, &str)] = &[
    ("Agents", "agents"),
    ("Canvas", "diagrams"),
    ("Files", "files"),
    ("Git", "git"),
    ("Todo", "todo"),
    ("Jobs", "jobs"),
    ("Board", "board"),
    ("Settings", "settings"),
    ("Browser", "browser"),
];

/// Other names of a view. "Notes" is the tab the reminders replaced: the `open_view` tool's description still names it,
/// and changing that text would re-read the cached prompt of a session that has loaded the tool. It names "Diagrams" too,
/// the Canvas tab's name until 30 Dec 2026: that is the view's id, which opens it as well ([`resolve_view`]).
const ALIASES: &[(&str, &str)] = &[("notes", "todo"), ("reminders", "todo")];

/// The view id that the name `name` opens, among the views on screen (`available`, the side view ids). The name is
/// matched case-free, with a leading "the" ignored; the view's id opens it too. An unknown name (or a view not on screen) is an error whose text
/// lists the names of the views on screen; nothing else changes.
pub fn resolve_view(name: &str, available: &[&str]) -> Result<&'static str, String> {
    let lowered = name.trim().to_lowercase();
    let wanted = lowered.strip_prefix("the ").unwrap_or(&lowered).trim();
    let wanted = ALIASES
        .iter()
        .find(|(alias, id)| *alias == wanted && available.contains(id))
        .map_or(wanted, |(_, id)| id);
    VIEW_NAMES
        .iter()
        .find(|(display, id)| (display.to_lowercase() == wanted || *id == wanted) && available.contains(id))
        .map(|(_, id)| *id)
        .ok_or_else(|| {
            let names: Vec<&str> = VIEW_NAMES
                .iter()
                .filter(|(_, id)| available.contains(id))
                .map(|(display, _)| *display)
                .collect();
            format!("No view called {name}. The views are: {}.", names.join(", "))
        })
}

/// The name the side bar shows for the view `id` (the id itself when it is not a known view).
pub fn display_name(id: &str) -> &str {
    VIEW_NAMES
        .iter()
        .find(|(_, view)| *view == id)
        .map_or(id, |(display, _)| display)
}
