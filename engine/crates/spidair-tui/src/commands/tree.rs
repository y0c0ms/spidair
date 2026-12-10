//! `/tree`: go back to an earlier user message of the session (Pi's tree navigator, minimal form). The list is the user
//! messages of the current branch, newest first; the host builds it when the command runs, so it is never stale.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "tree",
    description: "Go back to an earlier message and continue from there",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Tree)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_the_host_to_open_the_navigator() {
        assert_eq!(run("", &CommandData::default()), CommandOutcome::Send(AppCommand::Tree));
        assert_eq!(COMMAND.name, "tree");
    }
}
