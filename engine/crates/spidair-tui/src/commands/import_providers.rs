//! `/import-providers`: opens the panel that brings providers and keys over from omp, Pi, Claude Code, `OpenCode` and
//! Antigravity / Google ([`crate::overlay::import`]).

use super::{Command, CommandData, CommandOutcome};
use crate::overlay::{ImportPanel, Overlay};

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "import-providers",
    description: "Import providers and keys from omp, Pi, Claude Code, OpenCode, Antigravity / Google",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Overlay(Box::new(Overlay::Import(ImportPanel::new())))
}
