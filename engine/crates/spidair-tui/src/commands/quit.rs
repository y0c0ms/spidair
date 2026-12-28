//! `/quit`: leave the app (Pi: `Quit pi`). Only the bare name is a command: `/quit <text>` goes to the agent as a
//! prompt (see [`super::parse`]).

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "quit",
    description: "Quit spidair",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Quit)
}
