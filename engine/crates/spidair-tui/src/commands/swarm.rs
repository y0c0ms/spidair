//! `/swarm` and `/leads`: the subagent swarm mode, Simple (Me → Manager → Devs) or Leads (Me → Manager → Leads → Devs),
//! as the Node harness's `subagents-tree` extension. `/leads` is the same command under its second name.
//!
//! The host stores the choice on the session (Node's `subagents-tree.mode` entry) and says when it takes effect.

use super::{Command, CommandData, CommandOutcome, PickItem};
use crate::app::AppCommand;

/// The swarm topology a session's subagents use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwarmMode {
    /// Three layers: Me → Manager → Devs.
    Simple,
    /// Four layers: Me → Manager → Leads → Devs.
    Leads,
}

impl SwarmMode {
    /// The name the picks and notices show.
    pub fn name(self) -> &'static str {
        match self {
            Self::Simple => "Simple",
            Self::Leads => "Leads",
        }
    }

    /// The layers of the tree, as the picks show them.
    pub fn layers(self) -> &'static str {
        match self {
            Self::Simple => "3 layers: Me → Manager → Devs",
            Self::Leads => "4 layers: Me → Manager → Leads → Devs",
        }
    }
}

/// The command table row of `/swarm`.
pub(super) const COMMAND: Command = Command {
    name: "swarm",
    description: "Set the subagent swarm mode",
    argument_hint: Some("[simple|leads]"),
    inline: false,
    run,
};

/// The table row of `/leads`: the same handler under the second name.
pub(super) const LEADS: Command = Command {
    name: "leads",
    description: "Set the subagent swarm mode",
    argument_hint: Some("[simple|leads]"),
    inline: false,
    run,
};

fn run(args: &str, data: &CommandData) -> CommandOutcome {
    if args.is_empty() {
        let current = if data.leads_mode {
            SwarmMode::Leads
        } else {
            SwarmMode::Simple
        };
        let items = [SwarmMode::Simple, SwarmMode::Leads]
            .into_iter()
            .map(|mode| PickItem {
                label: mode.name().to_owned(),
                detail: Some(if mode == current {
                    format!("current · {}", mode.layers())
                } else {
                    mode.layers().to_owned()
                }),
                command: AppCommand::SetSwarm(mode),
            })
            .collect();
        return CommandOutcome::Pick {
            title: "Swarm mode".into(),
            items,
        };
    }
    match parse(args) {
        Some(mode) => CommandOutcome::Send(AppCommand::SetSwarm(mode)),
        None => CommandOutcome::Notice(format!("Unknown swarm mode \"{args}\". Use simple or leads.")),
    }
}

/// The mode a word names: `simple` or `leads`, and the on/off words of `/leads on|off` (`on` is Leads).
fn parse(word: &str) -> Option<SwarmMode> {
    match word.to_ascii_lowercase().as_str() {
        "simple" | "off" | "false" => Some(SwarmMode::Simple),
        "leads" | "on" | "true" => Some(SwarmMode::Leads),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(leads: bool) -> CommandData {
        CommandData {
            leads_mode: leads,
            ..CommandData::default()
        }
    }

    #[test]
    fn no_argument_picks_both_modes_and_marks_the_current_one() {
        let CommandOutcome::Pick { title, items } = run("", &data(true)) else {
            panic!("expected a pick")
        };
        assert_eq!(title, "Swarm mode");
        assert_eq!(items[0].label, "Simple");
        assert_eq!(items[0].command, AppCommand::SetSwarm(SwarmMode::Simple));
        assert_eq!(items[0].detail.as_deref(), Some("3 layers: Me → Manager → Devs"));
        assert_eq!(items[1].label, "Leads");
        assert_eq!(
            items[1].detail.as_deref(),
            Some("current · 4 layers: Me → Manager → Leads → Devs")
        );
    }

    #[test]
    fn no_argument_with_simple_marks_simple() {
        let CommandOutcome::Pick { items, .. } = run("", &data(false)) else {
            panic!("expected a pick")
        };
        assert!(items[0].detail.as_deref().is_some_and(|d| d.starts_with("current")));
        assert!(items[1].detail.as_deref().is_some_and(|d| !d.starts_with("current")));
    }

    #[test]
    fn the_words_choose_a_mode() {
        for word in ["simple", "Simple", "off", "false"] {
            assert_eq!(
                run(word, &data(true)),
                CommandOutcome::Send(AppCommand::SetSwarm(SwarmMode::Simple)),
                "{word}"
            );
        }
        for word in ["leads", "LEADS", "on", "true"] {
            assert_eq!(
                run(word, &data(false)),
                CommandOutcome::Send(AppCommand::SetSwarm(SwarmMode::Leads)),
                "{word}"
            );
        }
    }

    #[test]
    fn an_unknown_word_is_a_notice() {
        assert_eq!(
            run("deep", &data(false)),
            CommandOutcome::Notice("Unknown swarm mode \"deep\". Use simple or leads.".into())
        );
    }

    #[test]
    fn leads_is_the_same_command_under_its_own_name() {
        assert_eq!(LEADS.name, "leads");
        let data = data(false);
        assert_eq!((LEADS.run)("", &data), (COMMAND.run)("", &data));
        assert_eq!(COMMAND.name, "swarm");
        assert_eq!(SwarmMode::Leads.name(), "Leads");
    }
}
