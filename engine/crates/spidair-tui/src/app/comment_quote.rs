//! A quote of a page the operator selected in a document view: into the prompt for a comment, or to the agent as
//! approved. A comment spoken in voice mode goes to the agent without passing the prompt, so the host is told which
//! quote waits there.

use std::time::Instant;

use super::paste::prompt_command;
use super::{App, AppCommand};

#[derive(Debug, Default)]
pub(super) struct CommentQuote {
    /// The quote put in the prompt for a comment, while it is there.
    waiting: Option<String>,
    /// What the host was last told to put before the spoken comment.
    told: Option<String>,
}

impl App {
    pub(super) fn comment_on_quote(&mut self, quote: String, now: Instant) {
        self.insert_picked(&format!("{quote} "), now);
        self.give_prompt_keys();
        self.comment_quote.waiting = Some(quote);
        self.sync_spoken_quote();
    }

    pub(super) fn approve_quote(&mut self, text: String) {
        self.transcript.scroll_to_bottom();
        let command = prompt_command(text, self.running, false);
        self.send_command(command);
    }

    /// Tells the host the quote a spoken comment carries, when that changed: none with voice off, or once the prompt no
    /// longer holds it (sent by hand, or deleted).
    pub(super) fn sync_spoken_quote(&mut self) {
        let held = self.comment_quote.waiting.as_ref();
        if held.is_some_and(|quote| !self.editor.text().contains(quote.as_str())) {
            self.comment_quote.waiting = None;
        }
        let spoken = self
            .voice
            .strip
            .is_on()
            .then(|| self.comment_quote.waiting.clone())
            .flatten();
        if spoken != self.comment_quote.told {
            self.comment_quote.told.clone_from(&spoken);
            self.send_command(AppCommand::SpokenQuote(spoken));
        }
    }

    /// The host sent the spoken comment with `quote`: it leaves the prompt, and what else is typed there stays.
    pub(super) fn quote_was_spoken(&mut self, quote: &str) {
        let draft = self.editor.text();
        if draft.contains(quote) {
            let rest = draft.replacen(quote, "", 1);
            self.editor.set_text(rest.trim());
            self.dirty = true;
        }
        self.comment_quote = CommentQuote::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::UiRequest;
    use crate::panel::side::ViewRequest;
    use crate::theme::Theme;
    use crate::voice::strip::SpeechEvent;

    const QUOTE: &str = "[t.pdf p1 p1.t1] \"one\"";

    fn app(voice: bool) -> App {
        let mut app = App::new(Theme::default());
        if voice {
            app.handle_ui(UiRequest::Voice(SpeechEvent::Power(true)), Instant::now());
            app.take_outbox();
        }
        app
    }

    #[test]
    fn a_quote_for_a_comment_goes_into_the_prompt_and_waits_for_the_spoken_words() {
        let mut app = app(true);
        app.apply_view_request(ViewRequest::CommentQuote(QUOTE.into()), Instant::now());
        assert_eq!(app.editor.text(), format!("{QUOTE} "));
        assert_eq!(app.take_outbox(), [AppCommand::SpokenQuote(Some(QUOTE.into()))]);
        app.handle_ui(UiRequest::QuoteSpoken(QUOTE.into()), Instant::now());
        assert_eq!(app.editor.text(), "");
        app.tick(Instant::now());
        assert_eq!(app.take_outbox(), []);
    }

    #[test]
    fn a_quote_deleted_from_the_prompt_is_not_spoken_with() {
        let mut app = app(true);
        app.apply_view_request(ViewRequest::CommentQuote(QUOTE.into()), Instant::now());
        app.take_outbox();
        app.editor.set_text("something else");
        app.tick(Instant::now());
        assert_eq!(app.take_outbox(), [AppCommand::SpokenQuote(None)]);
    }

    #[test]
    fn with_voice_off_the_host_is_told_nothing() {
        let mut app = app(false);
        app.apply_view_request(ViewRequest::CommentQuote(QUOTE.into()), Instant::now());
        assert_eq!(app.take_outbox(), []);
    }

    #[test]
    fn an_approval_is_sent_at_once_and_the_draft_stays() {
        let mut app = app(false);
        app.editor.set_text("draft");
        app.apply_view_request(ViewRequest::ApproveQuote("q — OK, approved.".into()), Instant::now());
        assert_eq!(app.take_outbox(), [AppCommand::Prompt("q — OK, approved.".into())]);
        assert_eq!(app.editor.text(), "draft");
    }
}
