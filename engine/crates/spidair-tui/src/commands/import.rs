//! `/import`: the `/resume` panel on its sesync tab, the sessions sesync mirrors on this machine and its peers. The
//! engine only reads what sesync already publishes (see [`crate::overlay::resume`]); it never runs or installs sesync.
//! Without sesync the panel opens with a notice that says where it looked.

use super::{Command, CommandData, CommandOutcome};
use crate::overlay::{Overlay, ResumePanel};

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "import",
    description: "Import a session sesync mirrors (opens /resume on its sesync tab)",
    argument_hint: None,
    inline: false,
    run,
};

fn run(_args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Overlay(Box::new(Overlay::Resume(ResumePanel::sesync())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppCommand;
    use crate::component::Component;
    use crate::overlay::resume::{ResumeData, SESYNC_MISSING, Tab};
    use crate::overlay::{Panel, PanelOutcome};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn opened() -> Box<Overlay> {
        let CommandOutcome::Overlay(overlay) = run("", &CommandData::default()) else {
            panic!("/import opens a panel");
        };
        overlay
    }

    fn panel(overlay: Box<Overlay>) -> ResumePanel {
        let Overlay::Resume(panel) = *overlay else {
            panic!("the resume panel");
        };
        panel
    }

    #[test]
    fn import_opens_the_resume_panel_and_asks_the_host_for_the_sessions() {
        let mut overlay = opened();
        assert_eq!(overlay.take_outcome(), Some(PanelOutcome::Send(AppCommand::ResumeData)));
    }

    #[test]
    fn import_lands_on_the_sesync_tab_when_sesync_is_here() {
        let mut panel = panel(opened());
        panel.set_data(ResumeData {
            sesync: Some(Vec::new()),
            ..ResumeData::default()
        });
        assert_eq!(panel.tab(), Tab::Sesync);
    }

    #[test]
    fn import_without_sesync_says_where_it_looked_and_stays_on_this_folder() {
        let mut panel = panel(opened());
        panel.set_data(ResumeData::default());
        assert_eq!(panel.tab(), Tab::Folder);
        assert_eq!(panel.notice_text(), Some(SESYNC_MISSING));
    }

    #[test]
    fn a_later_refresh_does_not_jump_back_to_the_sesync_tab() {
        let mut panel = panel(opened());
        let data = ResumeData {
            sesync: Some(Vec::new()),
            ..ResumeData::default()
        };
        panel.set_data(data.clone());
        panel.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(panel.tab(), Tab::Folder, "tab wraps from sesync to this folder");
        panel.set_data(data);
        assert_eq!(panel.tab(), Tab::Folder);
    }
}
