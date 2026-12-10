//! `/rewind`: puts the files the agent edited back to their state before an earlier turn. Pi has no `/rewind`; the
//! wording follows the line mode of `spidair`. The host lists the turns, shows the diff and restores, in the select and
//! confirm dialogs.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "rewind",
    description: "Put the files back as they were before an earlier turn",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Rewind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_the_host_to_open_the_rewind_dialogs() {
        assert_eq!(
            run("", &CommandData::default()),
            CommandOutcome::Send(AppCommand::Rewind)
        );
        assert_eq!(COMMAND.name, "rewind");
    }
}
