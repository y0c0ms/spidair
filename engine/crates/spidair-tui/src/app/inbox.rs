//! The Inbox tab in the app: the session's snapshot the host sends, the commands the tab's keys raise, and the reply chip
//! the prompt shows when the operator attaches a thread (`enter` on a thread). The tab's rows and keys are in
//! [`crate::panel::side::inbox`]; the host answers the commands ([`AppCommand`]) and sends the next snapshot.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ratatui::text::Line;
use spidair_session::InboxItem;

use super::{App, AppCommand};
use crate::panel::side::inbox::{InboxView, local_offset_secs};
use crate::theme::Token;
use crate::widgets::Placement;

/// The widget that shows the reply chip above the editor (the app's own key).
const REPLY_WIDGET: &str = "spidair-reply";
/// The most characters of the question the chip shows.
const CHIP_LABEL_CHARS: usize = 80;

/// The thread the prompt's next message joins, and the question the chip names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReplyChip {
    /// The thread's inbox id.
    pub(super) thread: String,
    /// The question, one line.
    pub(super) label: String,
}

impl App {
    /// Takes the session's inbox snapshot for the Inbox view. The view's seen marks (the progress list on show) go to
    /// the host as a command.
    pub(super) fn set_inbox(&mut self, items: Vec<InboxItem>, now: Instant) {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let offset = local_offset_secs(SystemTime::now());
        let Some(view) = self.side.view_mut::<InboxView>() else {
            return;
        };
        view.set_items(items, now_ms, offset);
        let seen = view.seen_request();
        self.dirty = true;
        if let Some(request) = seen {
            self.apply_view_request(request, now);
        }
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

    /// The Inbox tab's `enter` on a thread: the prompt takes the thread as its reply, with a chip naming the question,
    /// and the keys go to the prompt.
    pub(super) fn attach_reply(&mut self, thread: String, label: &str) {
        let label: String = label
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(CHIP_LABEL_CHARS)
            .collect();
        self.reply = Some(ReplyChip { thread, label });
        self.sync_reply_chip();
        self.give_prompt_keys();
    }

    /// Backspace in an empty prompt takes the reply chip away. False when there is no chip.
    pub(super) fn drop_reply_chip(&mut self) -> bool {
        if self.reply.take().is_none() {
            return false;
        }
        self.sync_reply_chip();
        true
    }

    /// Shows the reply chip above the editor, or removes it.
    pub(super) fn sync_reply_chip(&mut self) {
        let lines = self.reply.as_ref().map(|chip| {
            vec![Line::styled(
                format!("↪ re: {} · backspace removes", chip.label),
                self.theme.fg(Token::Accent),
            )]
        });
        self.widgets.set_widget(REPLY_WIDGET, lines, Placement::AboveEditor);
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use spidair_session::{InboxItem, Speaker, Thread, ThreadLine};

    use super::*;
    use crate::app::AppCommand;
    use crate::theme::Theme;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// A thread the operator asked and the agent answered, so it is unread.
    fn answered_thread(id: &str, question: &str, answer: &str) -> InboxItem {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let line = |from, text: &str, at| ThreadLine {
            from,
            at,
            source: None,
            text: text.to_owned(),
            explicit: false,
        };
        InboxItem::Thread(Thread {
            id: id.to_owned(),
            // Recent: an answer older than seven days is grouped under the older header, out of the reply's reach.
            items: vec![
                line(Speaker::You, question, now - 2_000),
                line(Speaker::Me, answer, now - 1_000),
            ],
            done: false,
        })
    }

    #[test]
    fn a_reply_chip_joins_the_next_message_and_backspace_takes_it_away() {
        let now = Instant::now();
        let mut app = App::new(Theme::default());
        app.side.select("inbox");
        app.side.set_focused(true);
        app.set_inbox(vec![answered_thread("thread-1", "what model?", "whisper")], now);
        // r on the thread hands the prompt the reply, and the keys with it.
        assert!(app.side_key(key(KeyCode::Char('r')), now));
        assert_eq!(app.reply.as_ref().map(|c| c.thread.as_str()), Some("thread-1"));
        assert_eq!(app.reply.as_ref().map(|c| c.label.as_str()), Some("what model?"));
        assert!(!app.side.focused(), "the prompt has the keys");
        // Backspace in the empty prompt takes the chip away.
        assert_eq!(app.handle_key(key(KeyCode::Backspace), now), None);
        assert!(app.reply.is_none());
        // Attached again, the next message goes to the thread as a reply.
        app.attach_reply("thread-1".to_owned(), "what model?");
        assert_eq!(
            app.submit_prompt("look again".to_owned(), &[], false, now),
            Some(AppCommand::ReplyThread {
                thread: "thread-1".to_owned(),
                text: "look again".to_owned(),
            })
        );
        assert!(app.reply.is_none(), "the chip is used up by the send");
    }

    #[test]
    fn the_inbox_snapshot_sets_the_tab_badge() {
        let now = Instant::now();
        let mut app = App::new(Theme::default());
        app.set_inbox(vec![answered_thread("thread-1", "q", "a")], now);
        assert_eq!(app.side.view::<InboxView>().map(InboxView::unread), Some(1));
    }
}
