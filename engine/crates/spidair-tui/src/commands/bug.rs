//! `/bug`: Reports a bug to the Pi developers. The host runs the report flow (the description, the transcript, the
//! upload or the zip archive).

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "bug",
    description: "Report a bug to the Pi developers",
    argument_hint: Some("<description>"),
    inline: false,
    run,
};

fn run(args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Bug(args.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_named_for_its_command() {
        assert_eq!(COMMAND.name, "bug");
    }

    #[test]
    fn sends_the_description_it_was_given() {
        let data = CommandData::default();
        assert_eq!(
            run("it broke", &data),
            CommandOutcome::Send(AppCommand::Bug("it broke".into()))
        );
        assert_eq!(run("", &data), CommandOutcome::Send(AppCommand::Bug(String::new())));
    }
}
