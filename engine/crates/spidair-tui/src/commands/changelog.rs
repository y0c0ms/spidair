//! `/changelog`: Shows changelog entries. The host reads the changelog and shows it.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "changelog",
    description: "Show changelog entries",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Changelog)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_named_for_its_command() {
        assert_eq!(COMMAND.name, "changelog");
    }

    #[test]
    fn sends_the_changelog_command() {
        assert_eq!(
            run("", &CommandData::default()),
            CommandOutcome::Send(AppCommand::Changelog)
        );
    }
}
