//! `/todo`: Shows and edits the todo list. The host has the list (the session's), so the command sends the argument.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "todo",
    description: "Todo list: /todo shows it all, /todo collapse|expand sets the widget size, /todo clear empties it",
    argument_hint: None,
    inline: false,
    run,
};

fn run(args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Todo(args.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_named_for_its_command() {
        assert_eq!(COMMAND.name, "todo");
    }

    #[test]
    fn sends_the_argument_to_the_host() {
        let data = CommandData::default();
        assert_eq!(
            run("clear", &data),
            CommandOutcome::Send(AppCommand::Todo("clear".into()))
        );
        assert_eq!(run("", &data), CommandOutcome::Send(AppCommand::Todo(String::new())));
    }
}
