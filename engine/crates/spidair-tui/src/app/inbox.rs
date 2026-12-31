//! The session's inbox in the app: the snapshot the host sends, whose open questions the Todo tab's Needs you shows. The
//! tab's keys are its own (see [`crate::panel::side::todo`]); the answers and dismissals leave it as requests the app
//! sends to the host.

use spidair_session::InboxItem;

use super::{App, AppCommand};
use crate::panel::side::todo::TodoView;

impl App {
    /// Takes the session's inbox snapshot for the Todo tab's Needs you.
    pub(super) fn set_inbox(&mut self, items: &[InboxItem]) {
        let Some(todo) = self.side.view_mut::<TodoView>() else {
            return;
        };
        todo.set_questions(items);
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
    use std::time::Instant;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use spidair_session::{InboxItem, Question};

    use crate::Theme;
    use crate::app::{App, AppCommand};
    use crate::panel::side::Badge;
    use crate::panel::side::SideView;
    use crate::panel::side::board::BoardView;
    use crate::panel::side::todo::TodoView;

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
            handle: None,
            notice: false,
            closed: None,
        })
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// An app with the Todo tab current and focused, and `items` as its inbox snapshot.
    fn app_on_todo(items: &[InboxItem]) -> App {
        let mut app = App::new(Theme::default());
        app.set_inbox(items);
        app.side.select("todo");
        app.side.set_focused(true);
        app
    }

    #[test]
    fn the_todo_tab_shows_only_open_questions_of_the_snapshot_and_the_board_takes_none() {
        let mut app = App::new(Theme::default());
        app.set_inbox(&[
            question("open", None, false),
            question("answered", Some("yes"), false),
            question("dismissed", None, true),
        ]);
        let todo = app.side.view::<TodoView>().expect("the todo tab");
        assert_eq!(
            todo.badge(),
            Badge::Count(1),
            "one open question: the dismissed and answered ones are gone"
        );
        let board = app.side.view::<BoardView>().expect("the board tab");
        assert_eq!(board.needs_you(), 0, "the board's Needs you holds cards only");
    }

    #[test]
    fn an_option_picked_in_the_todo_tab_sends_the_answer_command() {
        let now = Instant::now();
        let mut app = app_on_todo(&[question("q1", None, false)]);
        assert!(app.side_key(key(KeyCode::Enter), now), "enter sends the default option");
        assert_eq!(
            app.take_outbox(),
            vec![AppCommand::AnswerQuestion {
                id: "q1".into(),
                answer: "skip".into()
            }]
        );
    }

    #[test]
    fn a_typed_answer_in_the_todo_tab_sends_the_answer_command_and_d_sends_the_dismissal() {
        let now = Instant::now();
        let mut app = app_on_todo(&[question("q2", None, false)]);
        app.side_key(key(KeyCode::Char('e')), now);
        for c in "north".chars() {
            app.side_key(key(KeyCode::Char(c)), now);
        }
        app.side_key(key(KeyCode::Enter), now);
        assert_eq!(
            app.take_outbox(),
            vec![AppCommand::AnswerQuestion {
                id: "q2".into(),
                answer: "north".into()
            }]
        );
        app.side_key(key(KeyCode::Char('d')), now);
        assert_eq!(app.take_outbox(), vec![AppCommand::InboxDone("q2".into())]);
    }
}
