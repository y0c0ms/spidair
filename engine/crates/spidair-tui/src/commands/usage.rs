//! `/usage`: the quotas and balances of the connected providers (Node's `extensions/usage`). The fetch is network I/O, so
//! the command only asks the host, which fetches the report and shows it. Node ignores the arguments; so does this.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "usage",
    description: "Show usage quotas and balances for connected providers (Anthropic, Anthropic API, OpenCode Go, Google Antigravity)",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Usage)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_the_host_for_the_report() {
        assert_eq!(
            run("", &CommandData::default()),
            CommandOutcome::Send(AppCommand::Usage)
        );
        // Node ignores the arguments of /usage.
        assert_eq!(
            run("extra", &CommandData::default()),
            CommandOutcome::Send(AppCommand::Usage)
        );
        assert_eq!(COMMAND.name, "usage");
        assert_eq!(
            COMMAND.description,
            "Show usage quotas and balances for connected providers (Anthropic, Anthropic API, OpenCode Go, Google Antigravity)"
        );
    }
}
