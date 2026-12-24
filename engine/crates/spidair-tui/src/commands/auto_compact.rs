//! `/auto-compact`: Auto-compacts at a context size. The host saves the size and applies it to the settings, so the
//! command sends the argument.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "auto-compact",
    description: "Auto-compact at a context size on every model with a larger window: /auto-compact 800k | 1.2m | 800000 | off | status",
    argument_hint: None,
    inline: false,
    run,
};

fn run(args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::AutoCompact(args.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_named_for_its_command() {
        assert_eq!(COMMAND.name, "auto-compact");
    }

    #[test]
    fn sends_the_argument_to_the_host() {
        let data = CommandData::default();
        assert_eq!(
            run("800k", &data),
            CommandOutcome::Send(AppCommand::AutoCompact("800k".into()))
        );
        assert_eq!(
            run("", &data),
            CommandOutcome::Send(AppCommand::AutoCompact(String::new()))
        );
    }
}
