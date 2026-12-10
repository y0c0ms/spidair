//! `/restart [path]`: hand this session over to a rebuilt `spidair`. The host preflights the candidate (it must
//! start, load the session and answer its version), then the terminal is restored and the candidate resumes the same
//! session in this terminal. No argument starts the binary this process was started from.

use super::{AppCommand, Command, CommandData, CommandOutcome};

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "restart",
    description: "Restart the engine into a rebuilt binary; the session resumes in the same terminal",
    argument_hint: Some("[path]"),
    inline: false,
    run,
};

fn run(args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Restart(args.trim().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_and_argument() {
        assert_eq!(COMMAND.name, "restart");
        assert_eq!(
            run(" target/release/spidair ", &CommandData::default()),
            CommandOutcome::Send(AppCommand::Restart("target/release/spidair".into()))
        );
        assert_eq!(
            run("", &CommandData::default()),
            CommandOutcome::Send(AppCommand::Restart(String::new()))
        );
    }
}
