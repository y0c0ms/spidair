//! `/thinking [level]`: set the thinking level (Pi: `/thinking` opens the selector, `/thinking <level>` sets it; an
//! unknown level is an error that lists the available ones).

use super::{Command, CommandData, CommandOutcome, PickItem};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "thinking",
    description: "Set the thinking level",
    argument_hint: Some("[level]"),
    inline: false,
    run,
};

fn run(args: &str, data: &CommandData) -> CommandOutcome {
    let levels = &data.thinking_levels;
    if levels.is_empty() {
        return CommandOutcome::Notice("No thinking levels are known yet.".into());
    }
    if args.is_empty() {
        let items = levels
            .iter()
            .map(|&level| PickItem {
                label: level.as_str().to_owned(),
                detail: (Some(level.as_str()) == data.thinking.as_deref()).then(|| "current".to_owned()),
                command: AppCommand::SetThinking(level),
            })
            .collect();
        return CommandOutcome::Pick {
            title: "Thinking level".into(),
            items,
        };
    }
    if let Some(&level) = levels.iter().find(|l| l.as_str().eq_ignore_ascii_case(args)) {
        return CommandOutcome::Send(AppCommand::SetThinking(level));
    }
    let names: Vec<&str> = levels.iter().map(|l| l.as_str()).collect();
    CommandOutcome::Notice(format!(
        "Unknown thinking level \"{args}\". Available levels: {}.",
        names.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_types::ThinkingLevel;

    fn data(levels: &[ThinkingLevel], current: Option<&str>) -> CommandData {
        CommandData {
            thinking: current.map(str::to_owned),
            thinking_levels: levels.to_vec(),
            ..CommandData::default()
        }
    }

    const SUPPORTED: [ThinkingLevel; 3] = [ThinkingLevel::Off, ThinkingLevel::Low, ThinkingLevel::High];

    #[test]
    fn no_argument_picks_the_supported_levels_with_the_current_one_marked() {
        let CommandOutcome::Pick { title, items } = run("", &data(&SUPPORTED, Some("low"))) else {
            panic!("expected a pick")
        };
        assert_eq!(title, "Thinking level");
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["off", "low", "high"]);
        assert_eq!(items[1].detail.as_deref(), Some("current"));
        assert_eq!(items[0].detail, None);
        assert_eq!(items[2].command, AppCommand::SetThinking(ThinkingLevel::High));
    }

    #[test]
    fn a_supported_level_is_sent_in_any_case() {
        assert_eq!(
            run("HIGH", &data(&SUPPORTED, None)),
            CommandOutcome::Send(AppCommand::SetThinking(ThinkingLevel::High))
        );
    }

    #[test]
    fn an_unsupported_or_unknown_level_is_a_notice_with_the_list() {
        let outcome = run("max", &data(&SUPPORTED, None));
        assert_eq!(
            outcome,
            CommandOutcome::Notice("Unknown thinking level \"max\". Available levels: off, low, high.".into())
        );
    }

    #[test]
    fn no_known_levels_is_a_notice() {
        assert!(matches!(run("", &data(&[], None)), CommandOutcome::Notice(_)));
        assert!(matches!(run("low", &data(&[], None)), CommandOutcome::Notice(_)));
    }
}
