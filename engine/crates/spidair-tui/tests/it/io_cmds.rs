//! `/export`, `/share` and `/copy` as the table runs them: each answers with the command the host gets, and `/export`'s
//! path argument is the whole text or a quoted one. `/settings` opens its panel (see `settings_panel`). The clipboard and the host's
//! work are tested where they are.

use spidair_tui::app::AppCommand;
use spidair_tui::commands::{CommandData, CommandOutcome, dispatch};

fn sent(line: &str) -> AppCommand {
    match dispatch(line, &CommandData::default()) {
        Some(CommandOutcome::Send(command)) => command,
        other => panic!("{line} should send a command, got {other:?}"),
    }
}

#[test]
fn each_io_command_sends_its_command() {
    assert_eq!(sent("/share"), AppCommand::Share);
    assert_eq!(sent("/copy"), AppCommand::Copy);
    assert_eq!(sent("/export"), AppCommand::Export(String::new()));
}

#[test]
fn export_takes_the_whole_path() {
    assert_eq!(sent("/export out.jsonl"), AppCommand::Export("out.jsonl".into()));
    assert_eq!(
        sent("/export   out.html  now"),
        AppCommand::Export("out.html  now".into())
    );
    assert_eq!(
        sent("/export \"reports/my session.html\""),
        AppCommand::Export("reports/my session.html".into())
    );
}
