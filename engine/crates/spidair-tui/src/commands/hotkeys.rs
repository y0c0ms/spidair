//! `/hotkeys`: show all keyboard shortcuts (Pi: `/hotkeys`), rendered from the key table ([`keys::TABLE`](crate::keys::TABLE)). The answer
//! is a multi-line notice: the first line is the title and each further line one shortcut (the app shows it as a
//! read-only list).

use super::{Command, CommandData, CommandOutcome};
use crate::keys::{PANEL, PanelContext, TABLE};

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "hotkeys",
    description: "Show all keyboard shortcuts",
    argument_hint: None,
    inline: false,
    run,
};

/// Known clashes with terminal shortcuts, each with its way out; listed after the bindings.
const CLASHES: &[&str] = &[
    "Known clashes:",
    "GNOME Terminal takes Alt+1…9 and Alt+0 to switch its tabs when it has several: unbind them in Preferences > Shortcuts, or click the icons (or use the wheel over the header).",
    "Windows Terminal binds Alt+arrows to pane focus: unbind them in its settings.json actions, or use Alt+1…9 and clicks.",
    "Alt+\\ (side panel) is rebindable as app.sidePanel.toggle in keybindings.json.",
];

/// What the prompt reads in the text itself.
const PROMPT: &[(&str, &str)] = &[
    ("/", "Commands"),
    ("@", "Files and folders of the project: Tab or Enter takes one"),
    (
        "!command",
        "Run it in your shell here; its output goes with your next message (Esc stops it)",
    ),
    ("!!command", "The same, and the model is not told"),
    (
        "\\! or \\/name",
        "The text as it is, for a message that starts with one of these",
    ),
];

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Notice(listing())
}

/// The keys as the list shows them; an action without a key says so (it takes one in `keybindings.json`).
fn keys_text(keys: &[&str]) -> String {
    if keys.is_empty() {
        "no key set".to_owned()
    } else {
        keys.join(" / ")
    }
}

/// The title and one line per binding: its keys (the defaults, `/`-separated) and its description.
fn listing() -> String {
    let table = TABLE
        .iter()
        .map(|row| format!("{:<24}{}", keys_text(row.keys), row.description));
    let panel = PANEL.iter().map(|row| {
        let scope = match row.context {
            PanelContext::Column => "side panel shown",
            PanelContext::Focused => "side panel focused",
            PanelContext::Diagrams => "Diagrams tab focused",
            PanelContext::Git => "Git tab focused",
            PanelContext::Todo => "Todo tab focused",
            PanelContext::Browser => "browser tab shown",
            PanelContext::Agents => "Agents tab focused",
        };
        format!("{:<24}{} ({scope})", row.keys.join(" / "), row.description)
    });
    let prompt = PROMPT
        .iter()
        .map(|(typed, does)| format!("{typed:<24}{does} (in the prompt)"));
    let rows = table.chain(panel).chain(prompt);
    std::iter::once("Keyboard shortcuts".to_owned())
        .chain(rows)
        .chain(CLASHES.iter().map(|&line| line.to_owned()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_every_binding_with_its_keys_and_action() {
        let text = listing();
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("Keyboard shortcuts"));
        let rows: Vec<&str> = lines.collect();
        assert_eq!(rows.len(), TABLE.len() + PANEL.len() + PROMPT.len() + CLASHES.len());
        for (line, row) in rows.iter().zip(TABLE) {
            assert!(line.starts_with(&format!("{:<24}", keys_text(row.keys))), "{line}");
            assert!(line.ends_with(row.description), "{line}");
        }
    }

    #[test]
    fn lists_the_panel_keys_after_the_table() {
        let text = listing();
        let rows: Vec<&str> = text.lines().skip(1 + TABLE.len()).collect();
        for row in PANEL {
            let key = row.keys.join(" / ");
            assert!(
                rows.iter()
                    .any(|line| line.starts_with(&format!("{key:<24}")) && line.contains(row.description)),
                "{key} missing from {rows:?}"
            );
        }
        assert!(text.contains("alt+0") && text.contains("ctrl+x"), "{text}");
    }

    #[test]
    fn lists_the_side_panel_toggle_and_the_known_clashes() {
        let text = listing();
        assert!(
            text.contains("alt+\\") && text.contains("Collapse or expand the side panel"),
            "{text}"
        );
        let tail: Vec<&str> = text.lines().rev().take(CLASHES.len()).collect();
        assert!(tail.iter().any(|l| l.contains("GNOME Terminal")), "{tail:?}");
        assert!(tail.iter().any(|l| l.contains("Windows Terminal")), "{tail:?}");
        assert!(tail.iter().any(|l| l.contains("app.sidePanel.toggle")), "{tail:?}");
    }

    #[test]
    fn lists_what_the_prompt_reads_in_the_text() {
        let text = listing();
        for (typed, does) in PROMPT {
            let row = format!("{typed:<24}{does}");
            assert!(
                text.lines().any(|line| line.starts_with(&row)),
                "{typed} missing from {text}"
            );
        }
    }
}
