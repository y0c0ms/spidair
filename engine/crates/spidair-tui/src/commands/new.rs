//! `/new`: start a fresh session (Pi: `/new` clears the conversation and opens a new session file). The host aborts a
//! running answer first, as Pi does.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "new",
    description: "Start a new session",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::NewSession)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_the_host_for_a_new_session() {
        assert_eq!(
            run("", &CommandData::default()),
            CommandOutcome::Send(AppCommand::NewSession)
        );
        assert_eq!(COMMAND.name, "new");
    }
}
