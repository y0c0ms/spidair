//! `/revert`: go back to before your last prompt and put its text back in the editor, to be edited and sent again. The
//! host aborts a running turn, moves the branch and prefills the editor; the files the agent changed are not restored.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "revert",
    description: "Go back to before your last prompt and put it back in the editor",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Revert)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_the_host_to_revert_the_last_prompt() {
        assert_eq!(
            run("", &CommandData::default()),
            CommandOutcome::Send(AppCommand::Revert)
        );
        assert_eq!(COMMAND.name, "revert");
        assert_eq!(
            COMMAND.description,
            "Go back to before your last prompt and put it back in the editor"
        );
    }
}
