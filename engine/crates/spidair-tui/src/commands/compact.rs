//! `/compact [instructions]`: compact the conversation now (Pi: `session.compact`). Custom instructions are not
//! supported by the engine's compaction yet (the rpc `compact` refuses them too), so they are refused here.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The message for instructions, the same as the rpc `compact` gives.
const NO_INSTRUCTIONS: &str = "compact: custom instructions are not supported by the spidair engine yet";

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "compact",
    description: "Compact the conversation now",
    argument_hint: Some("[instructions]"),
    inline: false,
    run,
};

fn run(args: &str, _data: &CommandData) -> CommandOutcome {
    if args.is_empty() {
        CommandOutcome::Send(AppCommand::Compact)
    } else {
        CommandOutcome::Notice(NO_INSTRUCTIONS.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compacts_without_arguments_and_refuses_instructions() {
        let data = CommandData::default();
        assert_eq!(run("", &data), CommandOutcome::Send(AppCommand::Compact));
        assert_eq!(
            run("keep the code", &data),
            CommandOutcome::Notice(NO_INSTRUCTIONS.into())
        );
        assert_eq!(COMMAND.name, "compact");
    }
}
