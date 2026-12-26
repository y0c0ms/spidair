//! `/reload`: reload keybindings, extensions, skills, prompts, themes and context files (Pi: `/reload`).

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "reload",
    description: "Reload keybindings, extensions, skills, prompts, themes, and context files",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Reload)
}
