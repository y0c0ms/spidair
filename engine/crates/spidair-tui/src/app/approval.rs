//! Approval across threads and tasks: the agent's approval gate asks through [`approval_bridge`], which sends the
//! question to the UI loop as [`UiRequest::Approve`] and waits for the answer on its reply channel. The answer is the
//! dialog's outcome: "Allow once", "Allow for this session" or Deny (Esc too). A question the UI loop never answers
//! (it ended, or the app dropped the dialog) is a Deny: nothing runs unasked.
//!
//! Every question carries an [`ApprovalId`], so its expiry names its own dialog: two tool calls asking at once queue two
//! dialogs, and the first one's deadline takes down only the first.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use spidair_approve::{Answer, AskBridge, AskRequest};
use spidair_types::BoxFuture;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use super::{App, UiRequest};
use crate::dialog::{Dialog, DialogOutcome};

/// How long an approval waits for the operator before it refuses. Silence is not consent, and a dialog left open (the
/// operator walked away, or the terminal is on another tab) must not hold a tool call open forever: the answer becomes
/// [`Answer::TimedOut`], and the dialog is taken down so a late click cannot land on a decision that was already made.
/// The operator's choice (28 Dec 2026): 60 s, long enough to answer from another device. The dialog counts them down.
pub(super) const APPROVAL_TIMEOUT: Duration = Duration::from_mins(1);

/// The id of one approval question: allocated by [`UiBridge::ask`], carried in [`UiRequest::Approve`] and named by
/// [`UiRequest::ApproveExpired`], so an expiry takes down the dialog of its own question and no other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ApprovalId(u64);

impl std::fmt::Display for ApprovalId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "approval {}", self.0)
    }
}

/// The bridge of the approval gate to the UI loop: its questions go to `ui`, its answers come back on the reply.
#[must_use]
pub fn approval_bridge(ui: UnboundedSender<UiRequest>) -> Arc<dyn AskBridge> {
    Arc::new(UiBridge {
        ui,
        next: AtomicU64::new(1),
    })
}

struct UiBridge {
    ui: UnboundedSender<UiRequest>,
    /// The id of the next question; each question takes one, so its expiry names it.
    next: AtomicU64,
}

impl AskBridge for UiBridge {
    fn ask(&self, request: AskRequest) -> BoxFuture<'_, Answer> {
        Box::pin(async move {
            let (reply, answer) = oneshot::channel();
            let id = ApprovalId(self.next.fetch_add(1, Ordering::Relaxed));
            let asked = UiRequest::Approve {
                id,
                request,
                until: Instant::now() + APPROVAL_TIMEOUT,
                reply,
            };
            if self.ui.send(asked).is_err() {
                return Answer::Deny;
            }
            match tokio::time::timeout(APPROVAL_TIMEOUT, answer).await {
                Ok(Ok(given)) => given,
                // The dialog went away (the app dropped it, or the loop ended): nothing runs unasked.
                Ok(Err(_)) => Answer::Deny,
                Err(_) => {
                    // The dialog is still on screen with a dead answer: take it down, and only it.
                    self.ui.send(UiRequest::ApproveExpired { id }).ok();
                    Answer::TimedOut(APPROVAL_TIMEOUT)
                }
            }
        })
    }
}

impl App {
    /// Moves the countdowns of the waiting approvals to `now`; true when the one on screen changed.
    pub(super) fn count_down(&mut self, now: Instant) -> bool {
        let mut shown = false;
        for (at, (dialog, _)) in self.dialogs.iter_mut().enumerate() {
            if let Dialog::Approval(question) = dialog {
                shown |= question.count_down(now) && at == 0;
            }
        }
        shown
    }

    /// When the countdown on screen shows another second.
    pub(super) fn countdown_deadline(&self) -> Option<Instant> {
        match self.dialogs.front() {
            Some((Dialog::Approval(question), _)) => question.next_count(),
            _ => None,
        }
    }
}

/// The answer a dialog outcome means. The choices are "Allow once" (index 0), "Allow for this session" (index 1, only
/// when `session` is offered) and Deny (the last index); Esc and anything else denies.
pub(super) fn answer(outcome: &DialogOutcome, session: bool) -> Answer {
    match outcome {
        DialogOutcome::Selected(0) => Answer::AllowOnce,
        DialogOutcome::Selected(1) if session => Answer::AllowSession,
        _ => Answer::Deny,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::task::JoinHandle;

    /// A bash question whose detail names the command, so two of them are told apart.
    fn question(detail: &str) -> AskRequest {
        AskRequest {
            tool: "bash".to_owned(),
            pattern: "rm *".to_owned(),
            summary: format!("bash: {detail}"),
            detail: detail.to_owned(),
            offers_session: true,
            deny_focused: false,
        }
    }

    /// One tool call's ask, on a task of its own, as the gate does it: it awaits the answer.
    fn ask(bridge: &Arc<dyn AskBridge>, detail: &str) -> JoinHandle<Answer> {
        let bridge = Arc::clone(bridge);
        let request = question(detail);
        tokio::spawn(async move { bridge.ask(request).await })
    }

    /// The screen as text, trailing blanks trimmed: what the operator would see.
    fn screen(app: &mut App) -> String {
        let (width, height) = (120, 40);
        let mut term = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
        term.draw(|frame| app.draw(frame)).expect("draw");
        let buf = term.backend().buffer();
        (0..height)
            .map(|y| {
                let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect::<Vec<_>>().concat();
                row.trim_end().to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// When the question of `request` is refused without an answer.
    fn until(request: &UiRequest) -> Instant {
        match request {
            UiRequest::Approve { until, .. } => *until,
            _ => panic!("an approval request"),
        }
    }

    /// `request`, refused without an answer at `end`.
    fn ending(request: UiRequest, end: Instant) -> UiRequest {
        match request {
            UiRequest::Approve { id, request, reply, .. } => UiRequest::Approve {
                id,
                request,
                until: end,
                reply,
            },
            other => other,
        }
    }

    fn press(key: KeyCode, app: &mut App, now: Instant) {
        assert_eq!(
            app.handle_terminal(Event::Key(KeyEvent::new(key, KeyModifiers::NONE)), now),
            None
        );
    }

    #[test]
    fn choices_map_to_answers_and_everything_else_denies() {
        assert_eq!(answer(&DialogOutcome::Selected(0), true), Answer::AllowOnce);
        assert_eq!(answer(&DialogOutcome::Selected(1), true), Answer::AllowSession);
        assert_eq!(answer(&DialogOutcome::Selected(2), true), Answer::Deny);
        assert_eq!(answer(&DialogOutcome::Cancelled, true), Answer::Deny);
        assert_eq!(answer(&DialogOutcome::Confirmed(true), true), Answer::Deny);
    }

    #[tokio::test(start_paused = true)]
    async fn an_unanswered_question_denies_at_the_deadline_and_takes_the_dialog_down() {
        let (ui, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let bridge = approval_bridge(ui);
        let question = ask(&bridge, "rm -rf build");
        // The UI loop has the question but the operator says nothing.
        let first = asked.recv().await.expect("the question reached the UI");
        assert!(matches!(first, UiRequest::Approve { .. }));
        let just_before = APPROVAL_TIMEOUT
            .checked_sub(Duration::from_millis(1))
            .expect("a second is a second");
        tokio::time::advance(just_before).await;
        assert!(!question.is_finished(), "nothing happens before the deadline");
        tokio::time::advance(Duration::from_millis(2)).await;
        assert_eq!(
            question.await.expect("the ask task finished"),
            Answer::TimedOut(APPROVAL_TIMEOUT)
        );
        assert!(
            matches!(asked.recv().await, Some(UiRequest::ApproveExpired { .. })),
            "the dialog is told to go"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_inside_the_deadline_is_the_answer() {
        let (ui, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let bridge = approval_bridge(ui);
        let question = ask(&bridge, "rm -rf build");
        let Some(UiRequest::Approve { reply, .. }) = asked.recv().await else {
            panic!("the question reached the UI");
        };
        reply.send(Answer::AllowOnce).expect("the approver is still there");
        assert_eq!(question.await.expect("ask finished"), Answer::AllowOnce);
        assert!(asked.try_recv().is_err(), "no expiry was sent");
    }

    /// Two calls asking at once queue two dialogs; the first one's deadline takes down only the first, and the answer
    /// the operator gives the second one (still on screen) is the one its call gets.
    #[tokio::test(start_paused = true)]
    async fn an_expiry_takes_down_its_own_dialog_only() {
        let (ui, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let bridge = approval_bridge(ui);
        let mut app = App::new(Theme::default());
        let now = Instant::now();

        let first = ask(&bridge, "rm -rf build");
        let first_request = asked.recv().await.expect("the first question reached the UI");
        let UiRequest::Approve { id: first_id, .. } = &first_request else {
            panic!("an approval request");
        };
        let first_id = *first_id;
        app.handle_ui(first_request, now);

        // The second call asks ten seconds later, so its own deadline is ten seconds after the first one's.
        tokio::time::advance(Duration::from_secs(10)).await;
        let second = ask(&bridge, "rm -rf target");
        let second_request = asked.recv().await.expect("the second question reached the UI");
        let UiRequest::Approve { id: second_id, .. } = &second_request else {
            panic!("an approval request");
        };
        let second_id = *second_id;
        assert_ne!(first_id, second_id, "each question has its own id");
        app.handle_ui(second_request, now);
        assert_eq!(app.dialogs(), 2, "two questions queue two dialogs");

        // The first deadline passes: its call denies itself and asks for its own dialog only.
        tokio::time::advance(Duration::from_secs(50)).await;
        let expiry = asked.recv().await.expect("the first expiry reached the UI");
        assert!(
            matches!(expiry, UiRequest::ApproveExpired { id } if id == first_id),
            "the expiry names the first question"
        );
        app.handle_ui(expiry, now);
        assert_eq!(
            first.await.expect("the first ask finished"),
            Answer::TimedOut(APPROVAL_TIMEOUT)
        );
        assert_eq!(app.dialogs(), 1, "the second question keeps its dialog");
        assert!(!second.is_finished(), "the second call still waits for its operator");
        assert!(
            screen(&mut app).contains("no answer within 60 s"),
            "the operator is told why the first dialog closed"
        );

        // The operator answers what is on screen now: the second call gets that answer.
        let shown = screen(&mut app);
        assert!(
            shown.contains("rm -rf target"),
            "the second question is the one shown: {shown}"
        );
        // A moment later: a key pressed as the first question closed answers nothing.
        press(KeyCode::Char('y'), &mut app, now);
        assert!(
            !second.is_finished() && app.dialogs() == 1,
            "pressed as the first one closed"
        );
        press(KeyCode::Char('y'), &mut app, now + Duration::from_secs(1));
        assert_eq!(second.await.expect("the second ask finished"), Answer::AllowOnce);
        assert_eq!(app.dialogs(), 0);
    }

    /// An expiry whose question was answered before the deadline lands on no dialog: nothing goes, and the operator is
    /// not told a call was denied.
    #[tokio::test(start_paused = true)]
    async fn an_expiry_after_the_answer_shows_nothing() {
        let (ui, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let bridge = approval_bridge(ui);
        let mut app = App::new(Theme::default());
        let now = Instant::now();

        let question = ask(&bridge, "rm -rf build");
        let request = asked.recv().await.expect("the question reached the UI");
        let UiRequest::Approve { id, .. } = &request else {
            panic!("an approval request");
        };
        let id = *id;
        app.handle_ui(request, now);
        press(KeyCode::Char('y'), &mut app, now);
        assert_eq!(question.await.expect("the ask finished"), Answer::AllowOnce);
        assert_eq!(app.dialogs(), 0, "the answer took the dialog");

        app.handle_ui(UiRequest::ApproveExpired { id }, now);
        assert_eq!(app.dialogs(), 0);
        let shown = screen(&mut app);
        assert!(
            !shown.contains("no answer within 60 s"),
            "no dialog closed, so nothing is said: {shown}"
        );
    }

    #[test]
    fn without_the_session_choice_index_one_is_deny() {
        assert_eq!(answer(&DialogOutcome::Selected(0), false), Answer::AllowOnce);
        assert_eq!(answer(&DialogOutcome::Selected(1), false), Answer::Deny);
    }

    /// The approval's 60 s run from the question: a report the user is reading must not hide it until it is refused. An
    /// Enter pressed to close the report just then allows nothing.
    #[tokio::test]
    async fn an_approval_goes_ahead_of_a_report_and_holds_the_typed_keys() {
        let (ui, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let bridge = approval_bridge(ui);
        let mut app = App::new(Theme::default());
        let now = Instant::now();
        app.handle_ui(
            UiRequest::Report {
                title: "Session".into(),
                lines: vec!["a line".into()],
            },
            now,
        );
        let pending = ask(&bridge, "rm -rf build");
        app.handle_ui(asked.recv().await.expect("asked"), now);
        assert!(screen(&mut app).contains("rm -rf build"), "the question is in front");
        press(KeyCode::Enter, &mut app, now + Duration::from_millis(100));
        assert_eq!(app.dialogs(), 2, "an enter meant for the report answers nothing");
        press(KeyCode::Char('y'), &mut app, now + Duration::from_secs(5));
        assert_eq!(pending.await.expect("answered"), Answer::AllowOnce);
        assert_eq!(app.dialogs(), 1, "the report is still there");
    }

    /// The operator's rule (28 Dec 2026): a question waits 60 s, and says how many of them are left while it waits.
    #[tokio::test]
    async fn a_question_counts_its_60_seconds_down_on_the_screen() {
        let (ui, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let bridge = approval_bridge(ui);
        let mut app = App::new(Theme::default());
        let before = Instant::now();
        let _pending = ask(&bridge, "rm -rf build");
        let request = asked.recv().await.expect("asked");
        let minute = before + APPROVAL_TIMEOUT..=Instant::now() + APPROVAL_TIMEOUT;
        assert!(minute.contains(&until(&request)), "a minute from the question");
        let start = until(&request).checked_sub(APPROVAL_TIMEOUT).expect("a minute ago");
        app.handle_ui(request, start);
        assert!(
            screen(&mut app).contains("Refused in 60 s without an answer."),
            "{}",
            screen(&mut app)
        );
        // Not `needs_draw`: a git read that ends just then asks for a draw too.
        assert!(
            !app.count_down(start + Duration::from_millis(100)),
            "the count is the same"
        );
        let wake = app.next_deadline(start).expect("the next second is waited for");
        assert!(wake > start && wake <= start + Duration::from_secs(1));
        for (after, left) in [(1_100, 59), (13_500, 47), (51_100, 9), (59_100, 1)] {
            app.tick(start + Duration::from_millis(after));
            assert!(app.needs_draw(), "{left} s: the count moved");
            let shown = screen(&mut app);
            assert!(
                shown.contains(&format!("Refused in {left} s without an answer.")),
                "{left}: {shown}"
            );
        }
        // Past the end the bridge takes the dialog down; until then the count stays at 0 and nothing spins.
        let end = start + Duration::from_mins(1);
        app.tick(end);
        assert!(screen(&mut app).contains("Refused in 0 s"));
        assert_ne!(app.next_wake(end).map(|(_, name)| name), Some("approval"));
    }

    /// The minute runs from the question: one that waited behind another shows what is left of its own.
    #[tokio::test]
    async fn a_question_that_waited_behind_another_shows_what_is_left_of_its_minute() {
        let (ui, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let bridge = approval_bridge(ui);
        let mut app = App::new(Theme::default());
        let first = ask(&bridge, "rm -rf build");
        let request = asked.recv().await.expect("asked");
        let start = Instant::now();
        app.handle_ui(request, start);
        let _second = ask(&bridge, "rm -rf target");
        let request = asked.recv().await.expect("asked");
        let end = until(&request);
        // The UI was busy for ten seconds before it took the second question.
        app.handle_ui(request, start + Duration::from_secs(10));
        let later = end.checked_sub(Duration::from_millis(39_500)).expect("before the end");
        app.tick(later);
        press(KeyCode::Char('n'), &mut app, later);
        assert_eq!(first.await.expect("answered"), Answer::Deny);
        app.tick(later);
        let shown = screen(&mut app);
        assert!(
            shown.contains("rm -rf target") && shown.contains("Refused in 40 s"),
            "{shown}"
        );
    }

    /// Only the count on the screen is drawn: the one of a question behind it moves unseen.
    #[tokio::test]
    async fn a_count_behind_the_question_on_screen_draws_nothing() {
        let (ui, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let bridge = approval_bridge(ui);
        let mut app = App::new(Theme::default());
        let now = Instant::now();
        let mut pending = Vec::new();
        for (detail, end) in [("rm -rf build", 40_000), ("rm -rf target", 40_500)] {
            pending.push(ask(&bridge, detail));
            let request = asked.recv().await.expect("asked");
            app.handle_ui(ending(request, now + Duration::from_millis(end)), now);
        }
        assert!(screen(&mut app).contains("Refused in 40 s"));
        let counted = |app: &mut App, ms: u64| app.count_down(now + Duration::from_millis(ms));
        assert!(!counted(&mut app, 600), "39.4 s and 39.9 s: the first still says 40");
        assert!(counted(&mut app, 1_100), "the first says 39");
    }

    /// A call that was cancelled (the run was stopped) takes its question with it.
    #[tokio::test]
    async fn the_question_of_a_cancelled_call_goes_at_the_next_tick() {
        let (ui, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let bridge = approval_bridge(ui);
        let mut app = App::new(Theme::default());
        let now = Instant::now();
        let pending = ask(&bridge, "rm -rf build");
        app.handle_ui(asked.recv().await.expect("asked"), now);
        let (reply, answer) = oneshot::channel();
        app.handle_ui(
            UiRequest::Confirm {
                title: "Sure?".into(),
                message: String::new(),
                reply,
            },
            now,
        );
        assert_eq!(app.dialogs(), 2);
        app.tick(now);
        assert_eq!(app.dialogs(), 2, "both are waited for");
        pending.abort();
        drop(pending.await);
        drop(answer);
        app.tick(now);
        assert_eq!(app.dialogs(), 0);
        assert!(!screen(&mut app).contains("no answer within"), "nothing timed out");
    }

    /// So does the questionnaire of a cancelled call.
    #[tokio::test]
    async fn the_questionnaire_of_a_cancelled_call_goes_too() {
        let mut app = App::new(Theme::default());
        let now = Instant::now();
        let args = serde_json::json!({"questions": [{"question": "Which?", "header": "Pick",
            "options": [{"label": "a", "description": "a"}, {"label": "b", "description": "b"}]}]});
        let questionnaire = spidair_ask::Questionnaire::from_args(args).expect("valid");
        let (reply, answer) = oneshot::channel();
        app.handle_ui(UiRequest::Ask(spidair_ask::AskRequest { questionnaire, reply }), now);
        app.tick(now);
        assert_eq!(app.dialogs(), 1);
        drop(answer);
        app.tick(now);
        assert_eq!(app.dialogs(), 0);
    }
}
