//! `/fork`: fork the session from a previous user message (Pi: `/fork`). The host does the work.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "fork",
    description: "Create a new fork from a previous user message",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Fork)
}
