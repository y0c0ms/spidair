//! The host side of the `set_swarm_mode` tool: the tool sends the requested `leadsMode` here, and the command loop gets
//! it as `/swarm` or `/leads` does, so the TUI state, the stored mode and the notice are the same as after the command.

use spidair_tui::app::AppCommand;
use spidair_tui::commands::SwarmMode;
use tokio::sync::mpsc::{UnboundedReceiver, WeakUnboundedSender};

/// Forwards each switch the tool asks for to the command loop, until the tool (and so the agent) is gone or the loop
/// has ended.
pub(crate) async fn forward_switches(mut switches: UnboundedReceiver<bool>, commands: WeakUnboundedSender<AppCommand>) {
    while let Some(leads) = switches.recv().await {
        let Some(commands) = commands.upgrade() else {
            break;
        };
        let mode = if leads { SwarmMode::Leads } else { SwarmMode::Simple };
        commands.send(AppCommand::SetSwarm(mode)).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::unbounded_channel;

    #[tokio::test]
    async fn each_switch_becomes_a_set_swarm_command_in_order() {
        let (switch_tx, switch_rx) = unbounded_channel();
        let (cmd_tx, mut cmds) = unbounded_channel();
        let forwarding = tokio::spawn(forward_switches(switch_rx, cmd_tx.downgrade()));
        switch_tx.send(true).unwrap();
        switch_tx.send(false).unwrap();
        drop(switch_tx);
        forwarding.await.unwrap();
        assert!(matches!(
            cmds.recv().await,
            Some(AppCommand::SetSwarm(SwarmMode::Leads))
        ));
        assert!(matches!(
            cmds.recv().await,
            Some(AppCommand::SetSwarm(SwarmMode::Simple))
        ));
    }
}
