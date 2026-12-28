//! `/mcp`: opens the MCP panel over the chat, with the servers of `mcp.json` ([`crate::overlay::mcp`]). The rows come from
//! the host (`AppCommand::McpData`); the command itself reads nothing.

use super::{Command, CommandData, CommandOutcome};
use crate::overlay::{McpPanel, Overlay};

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "mcp",
    description: "Manage MCP servers: state, tools, last error; enable, reconnect, sign in",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Overlay(Box::new(Overlay::Mcp(McpPanel::new())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppCommand;
    use crate::overlay::{Panel, PanelOutcome};

    #[test]
    fn mcp_opens_the_panel_and_asks_the_host_for_the_servers() {
        let CommandOutcome::Overlay(mut overlay) = run("", &CommandData::default()) else {
            panic!("/mcp opens a panel");
        };
        assert!(matches!(*overlay, Overlay::Mcp(_)));
        assert_eq!(overlay.take_outcome(), Some(PanelOutcome::Send(AppCommand::McpData)));
    }
}
