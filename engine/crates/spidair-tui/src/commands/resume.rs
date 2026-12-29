//! `/resume [filter]`: the sessions panel (see [`crate::overlay::resume`]). The command only opens it, with the filter
//! typed already when the line had one; the panel asks the host for the sessions as it opens (this folder's, the
//! machine's, and sesync's when sesync is installed) and takes the keys from there.

use super::{Command, CommandData, CommandOutcome};
use crate::overlay::{Overlay, ResumePanel};

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "resume",
    description: "Resume a session: this folder, the whole machine, or sesync",
    argument_hint: Some("[filter]"),
    inline: false,
    run,
};

fn run(args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Overlay(Box::new(Overlay::Resume(ResumePanel::new(args))))
}

/// One line of `text` for a session's title: its first non-empty line, cut to 60 characters with an ellipsis. The host
/// reads the first user message and hands it over through this, so a title is one line in every tab.
pub fn preview(text: &str) -> String {
    const MAX: usize = 60;
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    if line.chars().count() <= MAX {
        return line.to_owned();
    }
    let cut: String = line.chars().take(MAX).collect();
    format!("{cut}…")
}

/// A session's label for the lists the host builds that are not the panel's (`/rewind`'s turns): its first message
/// (or `(no messages)`) and its start, `YYYY-MM-DD HH:MM` (the timestamp of the session header, ISO 8601).
pub fn session_label(first: Option<&str>, timestamp: &str) -> String {
    let when: String = timestamp
        .chars()
        .take(16)
        .map(|c| if c == 'T' { ' ' } else { c })
        .collect();
    let text = first.map_or_else(|| "(no messages)".to_owned(), preview);
    format!("{text} · {when}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppCommand;
    use crate::commands::CommandData;
    use crate::overlay::Panel;

    #[test]
    fn the_command_opens_the_panel_with_the_filter_it_was_given() {
        let CommandOutcome::Overlay(overlay) = run("pars", &CommandData::default()) else {
            panic!("the panel");
        };
        let Overlay::Resume(panel) = *overlay else {
            panic!("the resume panel");
        };
        assert_eq!(panel.filter(), "pars");
        assert_eq!(panel.tab(), crate::overlay::resume::Tab::Folder);
        assert_eq!(panel.data(), None, "the host has not answered yet");
    }

    #[test]
    fn the_panel_asks_the_host_for_the_sessions_as_it_opens() {
        let CommandOutcome::Overlay(mut overlay) = run("", &CommandData::default()) else {
            panic!("the panel");
        };
        assert_eq!(
            overlay.take_outcome(),
            Some(crate::overlay::PanelOutcome::Send(AppCommand::ResumeData))
        );
        assert_eq!(overlay.take_outcome(), None);
    }

    #[test]
    fn a_preview_is_the_first_non_empty_line_cut_to_sixty() {
        assert_eq!(preview("  first line\nsecond"), "first line");
        assert_eq!(preview("\n\n  \nlater"), "later");
        let long = "x".repeat(70);
        assert_eq!(preview(&long), format!("{}…", "x".repeat(60)));
    }

    #[test]
    fn a_label_is_the_first_message_and_the_start() {
        assert_eq!(
            session_label(Some("fix it"), "2026-11-28T10:05:33.000Z"),
            "fix it · 2026-11-28 10:05"
        );
        assert_eq!(
            session_label(None, "2026-11-28T10:05:33.000Z"),
            "(no messages) · 2026-11-28 10:05"
        );
    }

    #[test]
    fn the_table_row_is_named_resume() {
        assert_eq!(COMMAND.name, "resume");
    }
}
