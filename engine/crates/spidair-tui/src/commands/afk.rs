//! `/afk`: away mode. `/afk [note]` turns it on (no questions, keep working until done or blocked) and `/afk off`
//! when the user is back. The host has the away extension, so the command only sends its argument.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row. The description is the away extension's own (`pi.registerCommand("afk")`).
pub(super) const COMMAND: Command = Command {
    name: "afk",
    description: "Away mode: /afk [note] while you are away (no questions, work until done or blocked), /afk off when back",
    argument_hint: None,
    inline: true,
    run,
};

fn run(args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Afk(args.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_named_for_its_command() {
        assert_eq!(COMMAND.name, "afk");
    }

    #[test]
    fn sends_the_argument_to_the_host() {
        let data = CommandData::default();
        assert_eq!(run("off", &data), CommandOutcome::Send(AppCommand::Afk("off".into())));
        assert_eq!(run("", &data), CommandOutcome::Send(AppCommand::Afk(String::new())));
    }
}
