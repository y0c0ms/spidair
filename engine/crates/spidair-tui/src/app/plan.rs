//! Plan approval across threads: the agent's `propose_plan` tool calls [`UiApproval::approve`] on its own thread,
//! which hands the plan to the UI loop and blocks until the user decides in the prompt area (see
//! [`PlanChoice`](crate::dialog::PlanChoice)).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};

use spidair_plan::{Approval, PlanApproval};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::dialog::DialogOutcome;

/// Feedback the model gets for a plan the user denied.
const REVISE: &str = "user did not approve this plan; revise it";
/// Feedback the model gets for a plan dismissed with Esc.
const DISMISSED: &str = "dismissed";

/// A plan waiting for the user, with the channel its answer goes back on.
pub(super) struct PlanRequest {
    pub(super) plan: String,
    pub(super) reply: SyncSender<DialogOutcome>,
}

/// The UI end of plan approval: made before the agent (its approver goes to `ProposePlan`) and handed to the app, which
/// is built on the UI thread, with `App::with_plan_mode`. Sendable, unlike the app.
pub struct PlanLink {
    pub(super) requests: UnboundedReceiver<PlanRequest>,
    pub(super) live: Arc<AtomicBool>,
}

/// The approver for `spidair_plan::ProposePlan::new` and the [`PlanLink`] the app takes. The approver blocks the
/// agent's thread until the user answers; it answers `Unavailable` until the UI loop runs, and after it has ended.
#[must_use]
pub fn plan_link() -> (Arc<dyn PlanApproval>, PlanLink) {
    let (requests, rx) = unbounded_channel();
    let live = Arc::new(AtomicBool::new(false));
    let approver = UiApproval {
        requests,
        live: Arc::clone(&live),
    };
    (Arc::new(approver), PlanLink { requests: rx, live })
}

/// The approver handed to `ProposePlan`. `live` is set once the UI loop runs; before that, or after it ended, there
/// is nobody to ask and [`Approval::Unavailable`] is answered at once.
pub(super) struct UiApproval {
    pub(super) requests: UnboundedSender<PlanRequest>,
    pub(super) live: Arc<AtomicBool>,
}

impl PlanApproval for UiApproval {
    fn approve(&self, plan: &str) -> Approval {
        if !self.live.load(Ordering::Acquire) {
            return Approval::Unavailable;
        }
        let (reply, answer) = sync_channel(1);
        if self
            .requests
            .send(PlanRequest {
                plan: plan.to_owned(),
                reply,
            })
            .is_err()
        {
            return Approval::Unavailable;
        }
        // The sender is dropped when the UI loop ends with the request unanswered: then nobody answers.
        match answer.recv() {
            Ok(DialogOutcome::Confirmed(true)) => Approval::Approved,
            Ok(DialogOutcome::Confirmed(false)) => Approval::Rejected(REVISE.into()),
            // A comment is the user's feedback for the model: the plan is revised with it.
            Ok(DialogOutcome::Submitted(feedback)) => Approval::Rejected(feedback),
            Ok(_) => Approval::Rejected(DISMISSED.into()),
            Err(_) => Approval::Unavailable,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};
    use tokio::sync::mpsc::error::TryRecvError;

    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;
    use spidair_plan::{PlanMode, ProposePlan};
    use spidair_types::{Tool, ToolContext, ToolOutcome, blocks_text};
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::Theme;
    use crate::app::App;
    use crate::panel::tabs::{Current, Hit, PLAN};

    /// How long a test waits for the other thread; a hang is a failure, not a stall.
    const WAIT: Duration = Duration::from_secs(5);

    /// Runs `propose_plan` on its own thread, as the agent does, and returns its answer.
    fn propose(mode: &PlanMode, approver: Arc<dyn PlanApproval>, plan: &str) -> JoinHandle<String> {
        let tool = ProposePlan::new(mode.clone(), approver);
        let args = json!({ "plan": plan });
        thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
            match rt.block_on(tool.execute("call-1".into(), args, ToolContext::default())) {
                Ok(ToolOutcome::Done(out)) => blocks_text(&out.content),
                other => panic!("unexpected outcome: {other:?}"),
            }
        })
    }

    /// The next plan request, as the UI loop receives it.
    fn next_plan(rx: &mut UnboundedReceiver<PlanRequest>) -> PlanRequest {
        let deadline = Instant::now() + WAIT;
        loop {
            match rx.try_recv() {
                Ok(req) => return req,
                Err(TryRecvError::Empty) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(1));
                }
                Err(e) => panic!("no plan request: {e:?}"),
            }
        }
    }

    /// The UI loop's view of the app: takes the plan channel the way [`App::run`] does.
    fn attached(mode: &PlanMode) -> (App, Arc<dyn PlanApproval>, UnboundedReceiver<PlanRequest>) {
        let (approver, link) = plan_link();
        let mut app = App::new(Theme::default()).with_plan_mode(mode.clone(), link);
        let rx = app.attach_plan();
        (app, approver, rx)
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), Instant::now());
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    /// The screen of `width` by `height` cells, one line per row, trailing blanks trimmed.
    fn screen_of(app: &mut App, width: u16, height: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let buf = term.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn screen(app: &mut App) -> String {
        screen_of(app, 100, 40)
    }

    fn finish(handle: JoinHandle<String>) -> String {
        let deadline = Instant::now() + WAIT;
        while !handle.is_finished() {
            assert!(Instant::now() < deadline, "propose_plan did not return");
            thread::sleep(Duration::from_millis(1));
        }
        handle.join().unwrap()
    }

    const PLAN_MD: &str =
        "# Migrate the store\n\n1. read the schema\n2. edit `store.rs`\n\n| step | done |\n|---|---|\n| read | no |";

    /// Proposes `plan` and shows it, as the agent's turn does.
    fn proposed(
        app: &mut App,
        approver: &Arc<dyn PlanApproval>,
        mode: &PlanMode,
        rx: &mut UnboundedReceiver<PlanRequest>,
        plan: &str,
    ) -> JoinHandle<String> {
        let handle = propose(mode, Arc::clone(approver), plan);
        app.handle_plan(next_plan(rx), Instant::now());
        handle
    }

    fn pending_mode() -> PlanMode {
        let mode = PlanMode::default();
        mode.set(true);
        mode
    }

    #[test]
    fn the_plan_opens_in_full_in_front_and_the_prompt_asks() {
        let mode = pending_mode();
        let (mut app, approver, mut rx) = attached(&mode);
        let handle = proposed(&mut app, &approver, &mode, &mut rx, PLAN_MD);
        assert_eq!(app.main_view(), &Current::Plan, "the plan tab is in front");
        let shown = screen(&mut app);
        assert!(shown.contains("Migrate the store"), "{shown}");
        assert!(
            shown.contains("read the schema") && shown.contains("store.rs"),
            "{shown}"
        );
        assert!(
            shown.contains("step") && shown.contains("done"),
            "the table is drawn: {shown}"
        );
        assert!(shown.contains("awaiting your decision"), "{shown}");
        assert!(
            shown.contains("Accept") && shown.contains("Deny") && shown.contains("Comment"),
            "{shown}"
        );
        assert!(
            !shown.contains("Approve this plan"),
            "the old question is gone: {shown}"
        );
        assert!(shown.contains("PLAN"), "the footer still shows plan mode while asking");
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(finish(handle), "Plan approved; plan mode is off. Proceed.");
    }

    #[test]
    fn a_accepts_turns_plan_mode_off_and_the_tab_stays_with_the_time() {
        let mode = pending_mode();
        let (mut app, approver, mut rx) = attached(&mode);
        let handle = proposed(&mut app, &approver, &mode, &mut rx, PLAN_MD);
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(finish(handle), "Plan approved; plan mode is off. Proceed.");
        assert!(!mode.enabled());
        let after = screen(&mut app);
        assert!(!after.contains("PLAN"), "badge clears after approval");
        assert!(
            after.lines().any(|l| l.contains("accepted ") && l.contains(':')),
            "{after}"
        );
        assert_eq!(app.dialogs(), 0);
        assert_eq!(app.main_view(), &Current::Plan, "the plan tab stays");
        assert!(
            app.tabs()
                .items(&app.edit)
                .iter()
                .any(|s| s.label == PLAN && s.closable)
        );
    }

    #[test]
    fn d_denies_with_revise_and_keeps_plan_mode() {
        let mode = pending_mode();
        let (mut app, approver, mut rx) = attached(&mode);
        let handle = proposed(&mut app, &approver, &mode, &mut rx, "a plan");
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(finish(handle), "user did not approve this plan; revise it");
        assert!(mode.enabled());
        assert!(screen(&mut app).contains("denied"));
    }

    #[test]
    fn esc_dismisses() {
        let mode = pending_mode();
        let (mut app, approver, mut rx) = attached(&mode);
        let handle = proposed(&mut app, &approver, &mode, &mut rx, "a plan");
        press(&mut app, KeyCode::Esc);
        assert_eq!(finish(handle), "dismissed");
        assert!(mode.enabled());
        let shown = screen(&mut app);
        assert!(shown.lines().any(|l| l.trim() == "dismissed"), "{shown}");
    }

    #[test]
    fn comment_sends_the_text_back_as_feedback_and_the_prompt_comes_back() {
        let mode = pending_mode();
        let (mut app, approver, mut rx) = attached(&mode);
        type_text(&mut app, "half a draft");
        let handle = proposed(&mut app, &approver, &mode, &mut rx, "a plan");
        // The typing has paused (see `App::typed_ahead`): the key is the plan's answer.
        app.last_typed = None;
        press(&mut app, KeyCode::Char('c'));
        let feedback = screen(&mut app);
        assert!(feedback.contains("feedback for the model"), "{feedback}");
        assert!(!feedback.contains("Accept"), "the choice is out of the way: {feedback}");
        assert!(!feedback.contains("half a draft"), "the draft is set aside: {feedback}");
        type_text(&mut app, "split step 2");
        press(&mut app, KeyCode::Enter);
        assert_eq!(finish(handle), "split step 2", "the comment is the feedback");
        assert!(mode.enabled());
        let after = screen(&mut app);
        assert!(after.contains("revision requested"), "{after}");
        assert!(
            after.contains("half a draft"),
            "the draft is back in the prompt: {after}"
        );
        assert_eq!(app.dialogs(), 0);
    }

    #[test]
    fn esc_in_the_feedback_box_goes_back_to_the_choice() {
        let mode = pending_mode();
        let (mut app, approver, mut rx) = attached(&mode);
        let handle = proposed(&mut app, &approver, &mode, &mut rx, "a plan");
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "never sent");
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.dialogs(), 1, "the decision waits");
        let shown = screen(&mut app);
        assert!(
            shown.contains("Accept") && !shown.contains("feedback for the model"),
            "{shown}"
        );
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(finish(handle), "Plan approved; plan mode is off. Proceed.");
    }

    #[test]
    fn a_revised_plan_replaces_the_tab_and_counts_the_revision() {
        let mode = pending_mode();
        let (mut app, approver, mut rx) = attached(&mode);
        let first = proposed(&mut app, &approver, &mode, &mut rx, "# First plan");
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "smaller steps");
        press(&mut app, KeyCode::Enter);
        assert_eq!(finish(first), "smaller steps");
        let second = proposed(&mut app, &approver, &mode, &mut rx, "# Second plan");
        let shown = screen(&mut app);
        assert!(shown.contains("revision 2"), "{shown}");
        assert!(
            shown.contains("Second plan") && !shown.contains("First plan"),
            "{shown}"
        );
        assert_eq!(
            app.tabs().items(&app.edit).iter().filter(|s| s.label == PLAN).count(),
            1,
            "one plan tab"
        );
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(finish(second), "Plan approved; plan mode is off. Proceed.");
        assert!(screen(&mut app).contains("revision 2 · accepted"));
    }

    #[test]
    fn the_decided_tab_closes_with_its_cross_and_the_pending_one_does_not() {
        let mode = pending_mode();
        let (mut app, approver, mut rx) = attached(&mode);
        let handle = proposed(&mut app, &approver, &mode, &mut rx, "a plan");
        screen(&mut app);
        let index = app
            .tabs()
            .items(&app.edit)
            .iter()
            .position(|s| s.label == PLAN)
            .expect("the plan tab");
        assert!(
            !app.tabs().hits().iter().any(|(_, hit)| *hit == Hit::Close(index)),
            "no cross while the decision waits"
        );
        press(&mut app, KeyCode::Char('d'));
        finish(handle);
        screen(&mut app);
        assert!(app.tabs().hits().iter().any(|(_, hit)| *hit == Hit::Close(index)));
        app.close_tab(index);
        assert!(
            !app.tabs().items(&app.edit).iter().any(|s| s.label == PLAN),
            "the tab is gone"
        );
        assert_eq!(app.main_view(), &Current::Agent, "the Agent is back in front");
    }

    #[test]
    fn the_scroll_keys_move_the_plan_while_it_waits() {
        let mode = pending_mode();
        let (mut app, approver, mut rx) = attached(&mode);
        let long = (1..=60).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n\n");
        let handle = proposed(&mut app, &approver, &mode, &mut rx, &long);
        let top = screen(&mut app);
        assert!(top.contains("line 1") && !top.contains("line 60"), "{top}");
        press(&mut app, KeyCode::Char('G'));
        let bottom = screen(&mut app);
        assert!(bottom.contains("line 60") && !bottom.contains("line 1\n"), "{bottom}");
        press(&mut app, KeyCode::Char('g'));
        // With the space: "line 10" to "line 19" are not the top.
        let back = screen(&mut app);
        assert!(back.contains("line 1 "), "g goes to the top:\n{back}");
        press(&mut app, KeyCode::Char('d'));
        finish(handle);
    }

    #[test]
    fn a_forty_column_terminal_keeps_the_choice_and_the_plan_readable() {
        let mode = pending_mode();
        let (mut app, approver, mut rx) = attached(&mode);
        let handle = proposed(&mut app, &approver, &mode, &mut rx, PLAN_MD);
        let shown = screen_of(&mut app, 40, 30);
        assert!(shown.contains("Accept") && shown.contains("Comment"), "{shown}");
        assert!(shown.contains("Migrate"), "{shown}");
        press(&mut app, KeyCode::Char('c'));
        let feedback = screen_of(&mut app, 40, 30);
        assert!(
            !feedback.contains("Accept"),
            "the feedback box takes the choice's place: {feedback}"
        );
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('a'));
        finish(handle);
    }

    #[test]
    fn snapshots_of_the_plan_tab_through_its_decision() {
        let mode = pending_mode();
        let (mut app, approver, mut rx) = attached(&mode);
        let handle = proposed(&mut app, &approver, &mode, &mut rx, PLAN_MD);
        insta::assert_snapshot!("plan_tab_pending", screen_of(&mut app, 100, 30));
        press(&mut app, KeyCode::Char('c'));
        type_text(&mut app, "keep the table");
        insta::assert_snapshot!("plan_tab_feedback", screen_of(&mut app, 100, 30));
        press(&mut app, KeyCode::Enter);
        finish(handle);
        insta::assert_snapshot!("plan_tab_revision_requested", screen_of(&mut app, 100, 30));
    }

    #[test]
    fn approver_blocks_until_the_user_answers() {
        let mode = pending_mode();
        let (mut app, approver, mut rx) = attached(&mode);
        let handle = propose(&mode, approver, "a plan");
        app.handle_plan(next_plan(&mut rx), Instant::now());
        thread::sleep(Duration::from_millis(50));
        assert!(!handle.is_finished(), "no answer yet: the agent waits");
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(finish(handle), "Plan approved; plan mode is off. Proceed.");
    }

    #[test]
    fn unavailable_before_the_loop_runs() {
        let mode = pending_mode();
        let (approver, link) = plan_link();
        let _app = App::new(Theme::default()).with_plan_mode(mode.clone(), link);
        assert_eq!(
            finish(propose(&mode, approver, "a plan")),
            "no approver available: plan recorded, plan mode stays on"
        );
        assert!(mode.enabled());
    }

    #[test]
    fn unavailable_after_the_loop_ended() {
        let mode = PlanMode::default();
        let (app, approver, rx) = attached(&mode);
        drop(app);
        drop(rx);
        assert_eq!(approver.approve("a plan"), Approval::Unavailable);
    }

    #[test]
    fn unavailable_when_the_loop_ends_while_a_plan_waits() {
        let mode = pending_mode();
        let (app, approver, rx) = attached(&mode);
        let handle = propose(&mode, approver, "a plan");
        thread::sleep(Duration::from_millis(50));
        // run() returns: its receiver and the dialog queue (with the reply sender) go away
        drop(rx);
        drop(app);
        assert_eq!(
            finish(handle),
            "no approver available: plan recorded, plan mode stays on"
        );
    }
}
