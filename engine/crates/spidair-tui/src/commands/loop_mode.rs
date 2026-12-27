//! `/loop [count|duration] [--while|--until '<cmd>'] [prompt]`: loop mode in the host — the prompt is submitted
//! again each time a run yields, until the bound is spent or the condition says stop; esc pauses it and `/loop`
//! again turns it off.
//!
//! The argument text is only pre-checked here: the parser and the decisions (the bound, the condition, the stall and
//! the decide-after-yield rule) live in the `spidair_loop` crate, and the driver in the host (`interactive`), which
//! parses the same text again with [`spidair_loop::parse`](fn@spidair_loop::parse). A typo therefore becomes a notice at once, with the
//! parser's own message and usage line, instead of a round trip to the host.
//!
//! Two arguments are the host's rather than the parser's: `/loop resume` picks a paused loop up and `/loop off`
//! ends it. They reach the host as plain argument text, like every other form.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "loop",
    description: "Loop: re-submit the prompt after every yield; esc pauses it, /loop again turns it off",
    argument_hint: Some("[count|duration] [--while|--until '<cmd>'] [prompt]"),
    inline: true,
    run,
};

fn run(args: &str, _data: &CommandData) -> CommandOutcome {
    match spidair_loop::parse(args) {
        Ok(_) => CommandOutcome::Send(AppCommand::Loop(args.trim().to_owned())),
        Err(message) => CommandOutcome::Notice(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_row_carries_the_name_and_omp_hint() {
        assert_eq!(COMMAND.name, "loop");
        assert_eq!(
            COMMAND.summary(),
            "[count|duration] [--while|--until '<cmd>'] [prompt] — Loop: re-submit the prompt after every yield; \
             esc pauses it, /loop again turns it off"
        );
    }

    #[test]
    fn bare_loop_and_a_plain_bound_send_the_argument_text() {
        let data = CommandData::default();
        assert_eq!(run("", &data), CommandOutcome::Send(AppCommand::Loop(String::new())));
        assert_eq!(run("10", &data), CommandOutcome::Send(AppCommand::Loop("10".into())));
    }

    #[test]
    fn a_condition_and_a_prompt_reach_the_host_unchanged() {
        let data = CommandData::default();
        let args = "20 --until 'cargo test' fix the failing tests";
        assert_eq!(run(args, &data), CommandOutcome::Send(AppCommand::Loop(args.into())));
    }

    #[test]
    fn a_bad_count_or_flag_is_a_notice_with_the_parsers_message() {
        let data = CommandData::default();
        let CommandOutcome::Notice(count) = run("0", &data) else {
            panic!("a zero count must not reach the host");
        };
        assert!(count.contains("positive integer"), "{count}");
        let CommandOutcome::Notice(flag) = run("--nope", &data) else {
            panic!("an unknown flag must not reach the host");
        };
        assert!(flag.contains("Usage: /loop"), "{flag}");
    }
}
