//! The messages queued for the running agent: the lines above the editor that show them (Node's pending messages, with
//! the hint that Alt+Up takes them back), and the restore Alt+Up asks the host for. The queue is the agent's: the app
//! shows what the agent reports (`AgentEvent::QueueUpdate`) and never changes it itself.

use std::time::Instant;

use ratatui::text::{Line, Span};
use spidair_types::without_voice_note;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::App;
use crate::keys::Action;
use crate::theme::Token;
use crate::widgets::{Level, Placement};

/// The widget that shows the queue above the editor. The app's own key: extensions set theirs under their own.
const QUEUE_WIDGET: &str = "spidair-queue";

/// Most lines one queued message takes; the rest is cut with an ellipsis.
const MAX_MESSAGE_LINES: usize = 3;

/// The queued messages as the agent reported them, and the width, stop state and wait their lines were laid out for
/// (`None`: not yet, or the texts changed since). The lines wrap to the transcript's column, which the side panel can narrow.
#[derive(Default)]
pub(super) struct QueueView {
    steering: Vec<String>,
    follow_up: Vec<String>,
    laid_out_for: Option<(u16, bool, bool)>,
}

impl App {
    /// Takes the queue the agent reported: a dim line per queued message (`Steering:` or `Follow-up:`) and the hint
    /// above the editor, laid out at the next draw ([`App::sync_queue`]). An empty queue removes them.
    pub(super) fn show_queue(&mut self, steering: &[String], follow_up: &[String]) {
        // The voice note in front of a message is for the model, not for the screen.
        let shown = |texts: &[String]| texts.iter().map(|t| without_voice_note(t).to_owned()).collect();
        self.queue = QueueView {
            steering: shown(steering),
            follow_up: shown(follow_up),
            laid_out_for: None,
        };
        self.dirty = true;
    }

    /// Lays the queue out for `width` columns, the transcript's (the band above the editor is that wide), and for the
    /// stop state and a waiting request (its hint changes with them). Redone only when one of them or the queue changed.
    pub(super) fn sync_queue(&mut self, width: u16, stop_armed: bool) {
        let state = (width, stop_armed, self.prompt.waiting());
        if self.queue.laid_out_for == Some(state) {
            return;
        }
        self.queue.laid_out_for = Some(state);
        let lines = if self.queue.steering.is_empty() && self.queue.follow_up.is_empty() {
            None
        } else {
            let dim = self.theme.fg(Token::Dim);
            // The band draws one column in from its left edge.
            let text_width = usize::from(width.saturating_sub(1)).max(1);
            let messages = self
                .queue
                .steering
                .iter()
                .map(|text| format!("Steering: {text}"))
                .chain(self.queue.follow_up.iter().map(|text| format!("Follow-up: {text}")));
            let wrapped = messages.flat_map(|text| wrap_message(&text.replace('\n', " "), text_width));
            let mut lines: Vec<Line<'static>> = wrapped.map(|line| Line::from(Span::styled(line, dim))).collect();
            lines.push(Line::from(Span::styled(
                fit_with_ellipsis(&self.queue_hint(stop_armed), text_width),
                dim,
            )));
            Some(lines)
        };
        self.widgets
            .set_uncapped_widget(QUEUE_WIDGET, lines, Placement::AboveEditor);
    }

    /// The hint under the queued messages: how to take them back, and how to interrupt the run and send them now. Once
    /// one esc press has armed the stop, the esc part says `esc again to stop`.
    /// While the run's request waits, the messages are sent when the wait ends, and esc gives them back.
    fn queue_hint(&self, stop_armed: bool) -> String {
        if self.prompt.waiting() {
            let edit = self
                .keymap
                .label(Action::Dequeue)
                .map(|key| format!(" · {key} to edit"))
                .unwrap_or_default();
            return format!("↳ sent when the wait ends · esc stops waiting{edit}");
        }
        let esc = if stop_armed {
            "esc again to stop"
        } else {
            "esc esc to interrupt the agent and send now"
        };
        match self.keymap.label(Action::Dequeue) {
            Some(key) => format!("↳ {key} to edit all queued messages · {esc}"),
            None => format!("↳ {esc}"),
        }
    }

    /// Puts `texts` into the editor, before what it holds.
    pub(super) fn put_back(&mut self, texts: &[String]) {
        let current = self.editor.text();
        let text = std::iter::once(texts.join("\n\n"))
            .chain(std::iter::once(current))
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        self.editor.set_text(&text);
    }

    /// The texts the host took back from the queue (Alt+Up): they go into the editor ahead of what it holds, as Node
    /// restores them. Nothing queued says so.
    pub(super) fn restore_queued(&mut self, texts: &[String], now: Instant) {
        if texts.is_empty() {
            self.widgets.notify("No queued messages to restore", Level::Info, now);
            return;
        }
        let count = texts.len();
        self.put_back(texts);
        let plural = if count > 1 { "s" } else { "" };
        self.widgets.notify(
            format!("Restored {count} queued message{plural} to editor"),
            Level::Info,
            now,
        );
    }
}

/// `text` in lines of at most `width` columns, breaking at spaces (a word longer than a line breaks inside it). More
/// than [`MAX_MESSAGE_LINES`] lines end with an ellipsis on the last one.
fn wrap_message(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.is_empty() {
            current.push_str(word);
        } else if current.width() + 1 + word.width() <= width {
            current.push(' ');
            current.push_str(word);
            continue;
        } else {
            lines.push(std::mem::take(&mut current));
            current.push_str(word);
        }
        while current.width() > width {
            // A grapheme wider than the room (two cells at width one) takes a row of its own: `prefix_within` gives nothing
            // for it, and a loop that drains nothing never ends (it also grew `lines` without bound: a draw that never ran
            // out, found by the chaos run at 4 columns).
            let head = match prefix_within(&current, width) {
                head if !head.is_empty() => head,
                _ => current.graphemes(true).next().unwrap_or_default().to_owned(),
            };
            current.drain(..head.len());
            lines.push(head);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.len() > MAX_MESSAGE_LINES {
        lines.truncate(MAX_MESSAGE_LINES);
        if let Some(last) = lines.last_mut() {
            *last = format!("{}…", prefix_within(last, width.saturating_sub(1)));
        }
    }
    lines
}

/// `text`, or its prefix that fits `width` columns with a trailing `…`.
fn fit_with_ellipsis(text: &str, width: usize) -> String {
    if text.width() <= width {
        text.to_owned()
    } else {
        format!("{}…", prefix_within(text, width.saturating_sub(1)))
    }
}

/// The longest prefix of `text` that fits in `width` columns (a wide first character may not fit: nothing is drawn
/// over the room).
fn prefix_within(text: &str, width: usize) -> String {
    crate::text::prefix_within(text, width).to_owned()
}

#[cfg(test)]
mod hostile {
    use proptest::prelude::*;
    use spidair_testkit::hostile::{cases, hostile_text};
    use unicode_width::UnicodeWidthStr;

    use super::*;

    /// A queued message that starts with a two-cell character at one cell used to loop forever (each pass drained
    /// nothing and pushed an empty line): the chaos run at 4 columns hung in the draw. Each wide character gets a row.
    #[test]
    fn a_wide_word_at_one_cell_gets_a_row_of_its_own() {
        let lines = within_two_seconds(|| wrap_message("中文", 1));
        assert_eq!(lines, ["中", "文"]);
    }

    /// Runs `f` on its own thread and fails when it does not return within two seconds.
    fn within_two_seconds<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(f()).ok());
        rx.recv_timeout(std::time::Duration::from_secs(2))
            .expect("the wrap did not return within two seconds")
    }

    proptest! {
        #![proptest_config(cases())]

        /// Every width from 0 to 8: the wrap returns, and from one cell up every line fits unless it is one grapheme that
        /// is wider than the line by itself.
        #[test]
        fn wrap_message_terminates_and_fits_at_small_widths(text in hostile_text(), width in 0usize..=8) {
            let lines = within_two_seconds(move || wrap_message(&text, width));
            for line in &lines {
                // At width 0 nothing fits, so only the return is checked there.
                prop_assert!(
                    width == 0
                        || UnicodeWidthStr::width(line.as_str()) <= width
                        || line.graphemes(true).count() <= 1,
                    "line {line:?} is wider than {width} cells"
                );
            }
        }

        /// A queued prompt's preview fits its width, for any text and any width from one cell.
        #[test]
        fn fit_with_ellipsis_fits_the_width(text in hostile_text(), width in 1usize..60) {
            prop_assert!(UnicodeWidthStr::width(fit_with_ellipsis(&text, width).as_str()) <= width);
        }

    }
}
