//! `/trust`: saves the project trust decision for this folder. The host shows the choice (it owns the trust store).

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "trust",
    description: "Save project trust decision for future sessions",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Trust)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_named_for_its_command() {
        assert_eq!(COMMAND.name, "trust");
    }

    #[test]
    fn asks_the_host_for_the_choice() {
        assert_eq!(
            run("", &CommandData::default()),
            CommandOutcome::Send(AppCommand::Trust)
        );
    }
}
