//! `/share`: share the session (Pi: `/share`). The host does the work.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "share",
    description: "Share this conversation as a secret GitHub gist (shown first, then asked)",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Share)
}
