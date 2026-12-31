//! `/rename <name>`: set the session display name (Pi: `/name <name>`). The host does the work.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "rename",
    description: "Set session display name",
    argument_hint: None,
    inline: false,
    run,
};

fn run(args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Name(args.to_owned()))
}
