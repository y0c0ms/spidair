//! The session's inbox in the app: the snapshot the host sends, whose open questions the Board's Needs you shows. The
//! Board's keys are the view's own (see [`crate::panel::side::board`]); the answers and dismissals leave it as requests
//! the app sends to the host.

use spidair_session::InboxItem;

use super::{App, AppCommand};
use crate::panel::side::board::BoardView;

impl App {
    /// Takes the session's inbox snapshot for the Board's Needs you.
    pub(super) fn set_inbox(&mut self, items: &[InboxItem]) {
        let Some(board) = self.side.view_mut::<BoardView>() else {
            return;
        };
        board.set_items(items);
        self.dirty = true;
    }

    /// Queues a command for the host. The run loop sends what is queued after each event.
    pub(super) fn send_command(&mut self, command: AppCommand) {
        self.outbox.push(command);
        self.dirty = true;
    }

    /// Takes the commands the app queued (see [`App::send_command`]).
    pub(super) fn take_outbox(&mut self) -> Vec<AppCommand> {
        std::mem::take(&mut self.outbox)
    }
}

#[cfg(test)]
mod tests {
    use spidair_session::{InboxItem, Question};

    use crate::Theme;
    use crate::app::App;
    use crate::panel::side::board::BoardView;

    fn question(id: &str, answer: Option<&str>, done: bool) -> InboxItem {
        InboxItem::Question(Question {
            id: id.into(),
            text: "tablet plug?".into(),
            run: None,
            options: vec!["yes".into(), "skip".into()],
            default: Some("skip".into()),
            recommended: None,
            answer: answer.map(str::to_owned),
            by_default: false,
            asked_at: 1,
            answered_at: None,
            done,
            also_asked: false,
        })
    }

    #[test]
    fn the_board_shows_only_open_questions_of_the_snapshot() {
        let mut app = App::new(Theme::default());
        app.set_inbox(&[
            question("open", None, false),
            question("answered", Some("yes"), false),
            question("dismissed", None, true),
        ]);
        let board = app.side.view::<BoardView>().expect("the board tab");
        let ids: Vec<&str> = board.questions().iter().map(|q| q.id.as_str()).collect();
        assert_eq!(ids, ["open"]);
        assert_eq!(board.needs_you(), 1);
    }
}
