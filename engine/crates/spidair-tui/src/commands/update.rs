//! `/update [check|rollback]`: install a newer signed release of the engine, or go back to the previous one.
//!
//! The check, the signature verification and the install are the host's (`spidair/src/cmd_update.rs`, over
//! `spidair-update`): this command only passes the argument on. The host shows the release and its notes and asks
//! before it installs anything; the previous version stays for `/update rollback`.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "update",
    description: "Update spidair from a signed release (or roll back to the previous version)",
    argument_hint: Some("[check|rollback]"),
    inline: false,
    run,
};

fn run(args: &str, _data: &CommandData) -> CommandOutcome {
    let action = args.trim();
    if !matches!(action, "" | "check" | "rollback") {
        return CommandOutcome::Notice(format!(
            "/update: unknown argument {action:?} (none, check or rollback)"
        ));
    }
    CommandOutcome::Send(AppCommand::Update(action.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_the_argument_the_host_understands() {
        assert_eq!(
            run("", &CommandData::default()),
            CommandOutcome::Send(AppCommand::Update(String::new()))
        );
        assert_eq!(
            run(" check ", &CommandData::default()),
            CommandOutcome::Send(AppCommand::Update("check".to_owned()))
        );
        assert_eq!(
            run("rollback", &CommandData::default()),
            CommandOutcome::Send(AppCommand::Update("rollback".to_owned()))
        );
    }

    #[test]
    fn an_unknown_argument_is_a_notice_not_an_install() {
        let outcome = run("latest", &CommandData::default());
        assert!(matches!(outcome, CommandOutcome::Notice(text) if text.contains("unknown argument")));
    }

    #[test]
    fn the_row_is_named_and_hinted() {
        assert_eq!(COMMAND.name, "update");
        assert_eq!(COMMAND.argument_hint, Some("[check|rollback]"));
    }
}
