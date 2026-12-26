//! `/logout [provider]`: remove provider authentication (Pi: `/logout`). The host does the work.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "logout",
    description: "Remove provider authentication",
    argument_hint: Some("[provider]"),
    inline: false,
    run,
};

/// One provider name at most; anything else is a usage notice.
fn run(args: &str, _data: &CommandData) -> CommandOutcome {
    if args.contains(char::is_whitespace) {
        return CommandOutcome::Notice("Usage: /logout [provider]".into());
    }
    CommandOutcome::Send(AppCommand::Logout(args.to_owned()))
}
