//! The Jobs tab in the app: what the agent's job events and the run snapshots tell it, and the confirm and message boxes
//! its `c` and `s` open. The tab's rows, detail pane and keys are in [`crate::panel::side::jobs`]; the answers come back
//! through [`App::finish_dialog`](super::App) as host commands.

use std::time::Instant;

use spidair_types::AgentEvent;

use super::{App, AppCommand, Reply};
use crate::dialog::{Confirm, Dialog, DialogOutcome, Input};
use crate::panel::side::jobs::JobsView;

impl App {
    /// Feeds the Jobs tab from a job event of the agent. A job that ends marks the tab's dot while it is not shown (see
    /// [`crate::panel::side::SidePanel::mark_unseen`]); a failure the tab is shown for is seen at once.
    pub(super) fn track_jobs(&mut self, ev: &AgentEvent, now: Instant) {
        let shown = self.side.current_id() == Some("jobs");
        let Some(jobs) = self.side.view_mut::<JobsView>() else {
            return;
        };
        let ended = match ev {
            AgentEvent::TurnEnd { .. } => {
                jobs.turn_ended();
                return;
            }
            AgentEvent::JobStarted {
                job_id,
                tool_call_id,
                summary,
                log,
            } => {
                jobs.job_started_from_call(job_id, tool_call_id, summary, log.clone(), now);
                false
            }
            AgentEvent::JobProgress { job_id, last_line } => {
                jobs.job_progress(job_id, last_line, now);
                false
            }
            AgentEvent::JobPid { job_id, pid } => {
                jobs.job_pid(job_id, *pid);
                false
            }
            AgentEvent::JobFinished {
                job_id,
                result,
                exit_code,
                cancelled,
            } => jobs.job_finished(job_id, result.is_error, *cancelled, *exit_code, now),
            _ => return,
        };
        if shown {
            jobs.acknowledge();
        }
        if ended {
            self.side.mark_unseen("jobs");
        }
    }

    /// Tells the Jobs tab where the runs keep their files: `runs_dir/<run id>`, the subagent registry's layout (see
    /// [`JobsView::set_runs_dir`]). The host sets it once, when it builds the app.
    pub fn set_runs_dir(&mut self, dir: std::path::PathBuf) {
        if let Some(jobs) = self.side.view_mut::<JobsView>() {
            jobs.set_runs_dir(dir);
        }
    }

    /// The Jobs tab's `c` on a background job: the confirm box asks before the job is cancelled.
    pub(super) fn ask_stop_job(&mut self, id: String, title: &str) {
        let confirm = Confirm::new_default_no("Cancel the job?", format!("Cancel {title} ({id})?"));
        self.dialogs.push_back((Dialog::Confirm(confirm), Reply::StopJob(id)));
        self.dirty = true;
    }

    /// The Jobs tab's `c` on a subagent run: the confirm box asks before the run is stopped for good.
    pub(super) fn ask_stop_run(&mut self, id: String, title: &str) {
        let confirm = Confirm::new_default_no("Stop the run?", format!("Stop {title} ({id}) for good?"));
        self.dialogs.push_back((Dialog::Confirm(confirm), Reply::StopRun(id)));
        self.dirty = true;
    }

    /// The Jobs tab's `s` on a subagent run: the message box takes the text. A run that waits for a reply gets it as
    /// the reply, a working one as a steering message (the host decides by the run's state).
    pub(super) fn ask_reply_run(&mut self, id: String) {
        let input = Input::new(format!("Message to run {id}"))
            .with_placeholder("a reply while it waits, else a steering message".to_owned());
        self.dialogs.push_back((Dialog::Input(input), Reply::RunMessage(id)));
        self.dirty = true;
    }

    /// The answer to a Jobs-tab box (see [`Reply`]): a yes cancels the job or stops the run, a text that is not blank
    /// goes to the run as a reply or steering message. Anything else (no, Esc) sends nothing.
    pub(super) fn answer_run_box(reply: Reply, outcome: DialogOutcome) -> Option<AppCommand> {
        let yes = outcome == DialogOutcome::Confirmed(true);
        match reply {
            Reply::StopJob(id) => yes.then_some(AppCommand::CancelJob(id)),
            Reply::StopRun(id) => yes.then_some(AppCommand::StopRun(id)),
            Reply::RunMessage(id) => match outcome {
                DialogOutcome::Submitted(text) if !text.trim().is_empty() => Some(AppCommand::ReplyRun { id, text }),
                _ => None,
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::layout::Rect;
    use spidair_subagents::{RunNode, RunStatus};
    use spidair_types::{AgentEvent, ToolOutput};

    use super::*;
    use crate::app::AppCommand;
    use crate::component::Component;
    use crate::theme::Theme;

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn run(id: &str, status: RunStatus) -> RunNode {
        RunNode {
            pid: None,
            id: id.to_owned(),
            parent: None,
            agent: "explore".to_owned(),
            model: None,
            thinking: None,
            task: "map the tree".to_owned(),
            status,
            depth: 0,
            cwd: PathBuf::from("/tmp"),
            worktree: None,
            output: PathBuf::from("/tmp/out.md"),
            started_ms: 1,
            ended_ms: None,
            turns: 1,
            tool_calls: 0,
            tokens: 0,
            cache_read: 0,
            cost_usd: 0.0,
            subtree_tokens: 0,
            subtree_cost_usd: 0.0,
            allocation: None,
            activity: "reading".to_owned(),
            question: None,
            children: Vec::new(),
        }
    }

    /// An app with the Jobs tab current and the column focused, and one running job `job-1`.
    fn app_with_job(now: Instant) -> App {
        let mut app = App::new(Theme::default());
        app.side.select("jobs");
        app.side.set_focused(true);
        app.handle_agent(
            &AgentEvent::JobStarted {
                job_id: "job-1".into(),
                tool_call_id: "c".into(),
                summary: "sleep 99".into(),
                log: None,
            },
            now,
        );
        app
    }

    /// The answer the front dialog gives to `key`, then the command its reply makes.
    fn answer(app: &mut App, key: KeyEvent, now: Instant) -> Option<AppCommand> {
        app.dialogs.front_mut().expect("a dialog is open").0.handle_key(key);
        app.finish_dialog(now)
    }

    #[test]
    fn a_turns_end_forgets_the_commands_its_calls_did_not_turn_into_jobs() {
        let now = Instant::now();
        let mut app = App::new(Theme::default());
        app.handle_agent(
            &AgentEvent::ToolExecutionStart {
                tool_call_id: "c".into(),
                tool_name: "bash".into(),
                args: serde_json::json!({"command": "echo forgotten"}),
            },
            now,
        );
        app.handle_agent(
            &AgentEvent::TurnEnd {
                message: Box::new(spidair_types::Message::User(spidair_types::UserMessage::new("hi"))),
                tool_results: Vec::new(),
            },
            now,
        );
        app.handle_agent(
            &AgentEvent::JobStarted {
                job_id: "job-1".into(),
                tool_call_id: "c".into(),
                summary: "the receipt".into(),
                log: None,
            },
            now,
        );
        let jobs = app.side.view::<JobsView>().expect("the jobs tab");
        assert_eq!(jobs.row("job-1").map(|row| row.title.as_str()), Some("the receipt"));
    }

    #[test]
    fn a_job_end_marks_the_tab_unseen_while_another_tab_is_shown() {
        let now = Instant::now();
        let mut app = app_with_job(now);
        app.side.select("agents");
        assert!(!app.side.is_unseen("jobs"), "a start is not news");
        app.handle_agent(
            &AgentEvent::JobFinished {
                job_id: "job-1".into(),
                result: ToolOutput::text("ok"),
                exit_code: Some(0),
                cancelled: false,
            },
            now,
        );
        assert!(app.side.is_unseen("jobs"), "the job ended unseen");
    }

    #[test]
    fn c_asks_first_and_a_yes_cancels_the_job() {
        let now = Instant::now();
        let mut app = app_with_job(now);
        assert!(app.side_key(key('c'), now));
        assert_eq!(app.dialogs(), 1, "the confirm box is open");
        assert_eq!(
            answer(&mut app, key('y'), now),
            Some(AppCommand::CancelJob("job-1".into()))
        );
        assert_eq!(app.dialogs(), 0);
    }

    #[test]
    fn c_then_no_leaves_the_job_running() {
        let now = Instant::now();
        let mut app = app_with_job(now);
        app.side_key(key('c'), now);
        assert_eq!(answer(&mut app, key('n'), now), None);
        assert_eq!(app.dialogs(), 0);
    }

    #[test]
    fn s_on_a_run_takes_a_message_that_goes_to_the_run() {
        let now = Instant::now();
        let mut app = App::new(Theme::default());
        app.side.select("jobs");
        app.side.set_focused(true);
        app.set_runs(&[run("run-a", RunStatus::Waiting)], now);
        assert!(app.side_key(key('s'), now));
        assert_eq!(app.dialogs(), 1, "the message box is open");
        for c in "ok".chars() {
            app.dialogs.front_mut().expect("open").0.handle_key(key(c));
        }
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            answer(&mut app, enter, now),
            Some(AppCommand::ReplyRun {
                id: "run-a".into(),
                text: "ok".into(),
            })
        );
    }

    #[test]
    fn a_run_that_fails_marks_the_tab_unseen() {
        let now = Instant::now();
        let mut app = App::new(Theme::default());
        app.side.select("agents");
        app.set_runs(&[run("run-a", RunStatus::Running)], now);
        assert!(!app.side.is_unseen("jobs"));
        app.set_runs(&[run("run-a", RunStatus::Failed)], now);
        assert!(app.side.is_unseen("jobs"));
    }

    /// The next deadline the side panel reports for `name` at `at`.
    fn side_deadline(app: &App, at: Instant, name: &str) -> Option<Instant> {
        app.side_deadlines(at)
            .into_iter()
            .find(|(id, _)| *id == name)
            .and_then(|(_, when)| when)
    }

    #[test]
    fn a_hidden_agents_tab_with_a_running_run_asks_for_no_redraw() {
        let now = Instant::now();
        let mut app = App::new(Theme::default());
        app.side_area = Rect::new(0, 0, 60, 30);
        app.side.select("git");
        app.set_runs(&[run("run-a", RunStatus::Running)], now);
        let later = now + Duration::from_millis(1500);
        assert!(
            !app.tick_side(later)[1].1,
            "hidden agents: the spinner and the elapsed time draw nothing"
        );
        assert_eq!(side_deadline(&app, later, "agents"), None, "hidden agents: no wake");
        app.side.select("agents");
        assert!(app.tick_side(later)[1].1, "shown agents: its clock moves");
        assert!(
            side_deadline(&app, later, "agents").is_some(),
            "shown agents: it wakes for its next frame"
        );
    }

    #[test]
    fn a_hidden_jobs_tab_with_a_running_run_asks_for_no_redraw() {
        let now = Instant::now();
        let mut app = App::new(Theme::default());
        app.side_area = Rect::new(0, 0, 60, 30);
        app.side.select("git");
        app.set_runs(&[run("run-a", RunStatus::Running)], now);
        let later = now + Duration::from_millis(1500);
        assert!(!app.tick_side(later)[2].1, "hidden jobs: no once-a-second refresh");
        assert_eq!(side_deadline(&app, later, "jobs"), None, "hidden jobs: no wake");
        app.side.select("jobs");
        assert!(
            app.tick_side(later)[2].1,
            "shown jobs: the elapsed times are drawn again"
        );
    }
}
