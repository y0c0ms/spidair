//! `/settings`: shows the Settings side tab (Pi: `/settings`), the last tab of the side panel. The rows come from the host
//! (see [`CommandData::settings`]); the tab saves each change itself (see [`crate::panel::side::settings`]).

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "settings",
    description: "Open settings menu",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::OpenSettingsTab)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{RowKind, SettingRow};
    use serde_json::Value;

    fn row(id: &str) -> SettingRow {
        SettingRow {
            section: crate::settings::Section::Harness,
            owner: None,
            id: id.into(),
            group: "View".into(),
            label: id.into(),
            kind: RowKind::Toggle,
            value: Value::Bool(true),
            help: String::new(),
            warn: None,
            save: None,
        }
    }

    #[test]
    fn the_table_row_has_the_name_and_no_argument() {
        assert_eq!(COMMAND.name, "settings");
        assert_eq!(COMMAND.argument_hint, None);
    }

    #[test]
    fn opens_the_settings_tab() {
        let data = CommandData {
            settings: vec![row("tui.bootAnimation")],
            ..CommandData::default()
        };
        assert_eq!(run("", &data), CommandOutcome::Send(AppCommand::OpenSettingsTab));
    }
}
