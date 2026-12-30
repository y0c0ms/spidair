//! `/skills`: the skills of this session and the skill shop (see [`crate::overlay::skills`]). The command only opens the
//! popup on its manage tab; the panel asks the host for the skills as it opens.

use super::{Command, CommandData, CommandOutcome};
use crate::overlay::{Overlay, SkillsPanel};

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "skills",
    description: "Manage this session's skills, and install skills from the shop",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Overlay(Box::new(Overlay::Skills(SkillsPanel::new())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skills_opens_the_manage_popup() {
        let outcome = run("", &CommandData::default());
        assert!(matches!(outcome, CommandOutcome::Overlay(o) if matches!(*o, Overlay::Skills(_))));
    }
}
