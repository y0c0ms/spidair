//! `/plan`: toggles plan mode (read-only until the agent's plan is approved). Shift+Tab cycles the thinking level, as
//! in Pi, so plan mode has this command instead of the key.

use super::{Command, CommandData, CommandOutcome};

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "plan",
    description: "Toggle plan mode (read-only until a plan is approved)",
    argument_hint: None,
    inline: true,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::TogglePlan
}
