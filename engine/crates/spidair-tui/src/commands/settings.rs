//! `/settings`: opens the settings panel over the chat (Pi: `/settings`). The rows come from the host (see
//! [`CommandData::settings`]); the panel saves each change itself (see [`crate::overlay::SettingsPanel`]).

use super::{Command, CommandData, CommandOutcome};
use crate::overlay::{Overlay, SettingsPanel};

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "settings",
    description: "Open settings menu",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, data: &CommandData) -> CommandOutcome {
    CommandOutcome::Overlay(Box::new(Overlay::Settings(SettingsPanel::new(data.settings.clone()))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{RowKind, SettingRow};
    use serde_json::Value;

    fn row(id: &str) -> SettingRow {
        SettingRow {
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
    fn opens_the_settings_panel_with_the_host_rows() {
        let data = CommandData {
            settings: vec![row("tui.bootAnimation")],
            ..CommandData::default()
        };
        let CommandOutcome::Overlay(overlay) = run("", &data) else {
            panic!("expected an overlay");
        };
        assert_eq!(*overlay, Overlay::Settings(SettingsPanel::new(data.settings)));
    }
}
