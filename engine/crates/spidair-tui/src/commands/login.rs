//! `/login [provider]`: configure provider authentication (Pi: `/login <provider>`). Bare `/login` opens the login panel
//! ([`crate::overlay::login`]); with a provider the host does the login directly.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;
use crate::overlay::{LoginPanel, Overlay};

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "login",
    description: "Configure provider authentication",
    argument_hint: Some("[provider]"),
    inline: false,
    run,
};

/// No argument opens the panel; one provider name at most, anything else is a usage notice (Pi: `/login <provider>`).
fn run(args: &str, data: &CommandData) -> CommandOutcome {
    if args.is_empty() {
        return CommandOutcome::Overlay(Box::new(Overlay::Login(LoginPanel::new(
            &data.login_signed_in,
            &data.login_external,
        ))));
    }
    if args.contains(char::is_whitespace) {
        return CommandOutcome::Notice("Usage: /login [provider]".into());
    }
    CommandOutcome::Send(AppCommand::Login(args.to_owned()))
}
