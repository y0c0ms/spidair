//! Unit tests of the active branches. The replay (tests/replay.rs) only reaches away-off lines, so these drive the
//! port through the same entry points and check the effects against the rules in index.ts and logic.ts.

use std::cell::Cell;

use serde_json::{Value, json};
use spidair_ext::effect::Effect;
use spidair_ext::event::{EventName, HostEvent};
use spidair_ext::registry::{Cx, Extension, RunningJob};
use spidair_ext::ui_state::UiState;

use crate::PortedExt;
use crate::config::{AwayConfig, ConfigFiles};
use crate::logic::{
    EventKind, Signal, TodoItem, TodoState, TodoStatus, Watchdog, failure_lines, hhmm, is_blocked, is_subagent_notice,
    js_num, js_number, js_truthy, stall_due, stall_text,
};

const T0: f64 = 1_700_000_000_000.0;
const MINUTE: f64 = 60_000.0;

thread_local! {
    static NOW: Cell<f64> = const { Cell::new(T0) };
}

fn test_clock() -> f64 {
    NOW.with(Cell::get)
}

fn set_now(ms: f64) {
    NOW.with(|c| c.set(ms));
}

struct Harness {
    ext: PortedExt,
    ui: UiState,
    effects: Vec<Effect>,
}

impl Harness {
    fn new() -> Self {
        set_now(T0);
        let mut h = Harness {
            ext: PortedExt::with_clock(test_clock),
            ui: UiState::default(),
            effects: Vec::new(),
        };
        h.with_cx(PortedExt::load);
        // The machine must not change the test: the config files, and the live subagent run folders under the temp dir,
        // are replaced by the defaults and an empty folder list (`watchSubagentDirs: []`).
        h.ext.cfg = AwayConfig {
            watch_subagent_dirs: Some(Vec::new()),
            ..AwayConfig::default()
        };
        h.effects.clear();
        h
    }

    fn with_cx<R>(&mut self, f: impl FnOnce(&mut PortedExt, &mut Cx<'_>) -> R) -> R {
        let mut cx = Cx {
            ui: &mut self.ui,
            effects: &mut self.effects,
        };
        f(&mut self.ext, &mut cx)
    }

    fn event(&mut self, name: EventName, payload: Value) -> Value {
        let event = HostEvent::new(name, payload);
        self.with_cx(|ext, cx| ext.on_event(&event, cx))
    }

    fn command(&mut self, args: &str) -> Value {
        self.with_cx(|ext, cx| ext.command("afk", args, cx))
            .unwrap_or(Value::Null)
    }

    fn take(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }
}

/// The `(text, trigger_turn)` of every `send_message` effect, in order.
fn sends(effects: &[Effect]) -> Vec<(String, bool)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::SendMessage { text, trigger_turn } => Some((text.clone(), *trigger_turn)),
            _ => None,
        })
        .collect()
}

/// The text of every `system_notice` effect, in order (the away report reaches the agent this way).
fn system_notices(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::SystemNotice { text } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn notices(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Notify { message, .. } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

fn item(id: u64, text: &str, status: TodoStatus) -> TodoItem {
    TodoItem {
        id,
        text: text.to_string(),
        status,
    }
}

fn tool_call(name: &str) -> Value {
    json!({"toolName": name, "toolCallId": "id-1", "input": {"question": "which one?"}})
}

#[test]
fn afk_command_turns_on_and_says_so_once() {
    let mut h = Harness::new();
    assert!(h.command("").is_null());
    let effects = h.take();
    assert_eq!(
        notices(&effects),
        vec!["Away mode on. Type anything (or /afk off) when you are back.".to_string()]
    );
    // The rules go in without a turn: the list is empty, so nothing is open.
    let rules = sends(&effects);
    assert_eq!(rules.len(), 1);
    assert!(
        rules[0]
            .0
            .starts_with("The user is away (away mode). Until they return:\n")
    );
    assert!(!rules[0].1);
    h.command("");
    assert_eq!(
        notices(&h.take()),
        vec!["Away mode is already on. /afk off when you are back.".to_string()]
    );
}

#[test]
fn afk_command_with_open_items_starts_a_turn_and_keeps_the_note() {
    let mut h = Harness::new();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "port the tests", TodoStatus::Pending)],
    });
    h.command("  finish the pilot  ");
    let sent = sends(&h.take());
    assert_eq!(sent.len(), 1);
    assert!(sent[0].0.ends_with("\nThe user said: finish the pilot"));
    assert!(sent[0].1, "open items start the work right away");
}

#[test]
fn ask_user_question_is_blocked_only_while_away() {
    let mut h = Harness::new();
    let off = h.event(EventName::ToolCall, tool_call("ask_user_question"));
    assert!(off.is_null(), "away is off: the question goes through");

    h.command("");
    h.take();
    let blocked = h.event(EventName::ToolCall, tool_call("ask_user_question"));
    assert_eq!(blocked["block"], json!(true));
    assert!(
        blocked["reason"]
            .as_str()
            .is_some_and(|r| r.starts_with("The user is away (away mode), so nobody can answer."))
    );
    let other = h.event(EventName::ToolCall, tool_call("bash"));
    assert!(other.is_null());
}

/// The effect after the status line of the return: the rules the activation sent are taken back (see `turn_off`).
fn assert_withdraws_the_rules(effect: &Effect) {
    assert!(
        matches!(effect, Effect::WithdrawQueued { texts } if texts.len() == 1 && texts[0].starts_with("The user is away")),
        "the rules sent with the activation are taken back: {effect:?}"
    );
}

#[test]
fn the_return_report_lists_what_was_answered_for_the_user() {
    let mut h = Harness::new();
    h.command("");
    h.take();
    h.event(EventName::ToolCall, tool_call("ask_user_question"));
    h.take();
    h.event(EventName::Input, json!({"text": "back", "source": "interactive"}));
    // The todo read (getBranch) is recorded as unsupported before the report; then the status line is cleared (has_ui
    // defaults to true), then the prompts away sent while on are taken back (#24), then the report.
    let effects = h.take();
    assert!(matches!(&effects[0], Effect::Unsupported { detail } if detail == "ctx.sessionManager.getBranch"));
    assert!(matches!(&effects[1], Effect::SetStatus { key, text: None } if key == "spidair-away"));
    assert_withdraws_the_rules(&effects[2]);
    let report_text = match &effects[3] {
        Effect::Notify { level, message } => {
            assert_eq!(level, "info");
            message.clone()
        }
        other => panic!("expected notify first, got {other:?}"),
    };
    assert!(
        report_text.starts_with("Away mode off (away 0 min, since 22:13 UTC)."),
        "{report_text}"
    );
    assert!(report_text.contains("Answered for you:"));
    assert!(report_text.contains("the agent wanted to ask {\"question\":\"which one?\"}: blocked, it decided itself"));
    assert_eq!(system_notices(&effects), vec![report_text]);
    assert!(sends(&effects).is_empty(), "the report is not a steer");
    assert!(!h.ext.dialog_hook_active());
}

#[test]
fn the_status_line_is_written_only_when_the_host_has_a_ui() {
    let mut h = Harness::new();
    h.ext.set_has_ui(false);
    h.command("");
    assert!(!h.take().iter().any(|e| matches!(e, Effect::SetStatus { .. })));
    h.ext.set_has_ui(true);
    h.event(EventName::SessionStart, json!({"reason": "startup"}));
    let effects = h.take();
    let status = matches!(&effects[..], [Effect::SetStatus { key, text: Some(t) }] if key == "spidair-away" && t == "afk since 22:13 UTC");
    assert!(status, "{effects:?}");
    h.command("off");
    assert!(
        h.take()
            .iter()
            .any(|e| matches!(e, Effect::SetStatus { text: None, .. }))
    );
}

#[test]
fn typed_afk_and_non_interactive_input_do_not_turn_it_off() {
    let mut h = Harness::new();
    h.command("");
    h.take();
    h.event(EventName::Input, json!({"text": "/afk", "source": "interactive"}));
    h.event(EventName::Input, json!({"text": "hello", "source": "rpc"}));
    assert_eq!(h.take(), Vec::new());
    assert!(h.ext.dialog_hook_active());
}

#[test]
fn settled_with_no_list_asks_for_one_once() {
    let mut h = Harness::new();
    h.command("");
    h.take();
    h.event(EventName::AgentSettled, json!({"aborted": false}));
    let first = sends(&h.take());
    assert_eq!(first.len(), 1);
    assert!(
        first[0]
            .0
            .starts_with("Away mode: the user is still away. If any planned work is left")
    );
    assert!(first[0].1);
    h.event(EventName::AgentSettled, json!({"aborted": false}));
    assert_eq!(sends(&h.take()), Vec::new());
}

#[test]
fn settled_nudges_with_open_items_then_stops_after_two_unchanged_nudges() {
    let mut h = Harness::new();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "a", TodoStatus::Pending), item(2, "b", TodoStatus::InProgress)],
    });
    h.command("");
    h.take();
    let mut texts = Vec::new();
    for _ in 0..3 {
        h.event(EventName::AgentSettled, json!({"aborted": false}));
        texts.extend(sends(&h.take()).into_iter().map(|(t, _)| t));
    }
    assert_eq!(texts.len(), 2, "two nudges, then the list is left alone");
    assert!(texts[0].starts_with(
        "Away mode: the user is still away and 2 todo items are open:\n- #1 a (pending)\n- #2 b (in_progress)\n"
    ));
    // A list that is all blocked ends the run without a message.
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "a", TodoStatus::Blocked)],
    });
    h.event(EventName::AgentSettled, json!({"aborted": false}));
    assert_eq!(sends(&h.take()), Vec::new());
}

#[test]
fn a_nudge_is_a_round_of_the_shared_engine() {
    let mut h = Harness::new();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "a", TodoStatus::Pending)],
    });
    h.command("");
    h.take();
    let stall = |h: &Harness| h.ext.st.as_ref().map(|s| s.engine.stall().clone()).unwrap_or_default();
    h.event(EventName::AgentSettled, json!({"aborted": false}));
    h.take();
    assert_eq!(
        stall(&h).fingerprint(),
        Some("1:pending:a"),
        "the engine holds the list"
    );
    assert_eq!(stall(&h).unchanged(), 0, "a new fingerprint is no unchanged round");
    h.event(EventName::AgentSettled, json!({"aborted": false}));
    h.take();
    assert_eq!(stall(&h).unchanged(), 1, "the same list again is one unchanged round");
}

/// A running background job of `tool`, as the host gives it.
fn job(tool: &str) -> RunningJob {
    RunningJob {
        id: "job-1".into(),
        tool: tool.into(),
        summary: "what runs".into(),
        logs: Vec::new(),
    }
}

/// Away on, with one open item, and nothing queued.
fn away_with_an_open_item() -> Harness {
    let mut h = Harness::new();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "a", TodoStatus::Pending)],
    });
    h.command("");
    h.take();
    h
}

/// The run settles; what away sends then.
fn settle(h: &mut Harness) -> Vec<(String, bool)> {
    h.event(EventName::AgentSettled, json!({"aborted": false}));
    sends(&h.take())
}

/// The agent ends its turn while a subagent works for it: it was told twice to go on, and then away went to rest, so nothing
/// moved any more when the subagent's report came. The counts came from a bus the engine does not have.
#[test]
fn a_held_run_does_not_get_a_nudge() {
    let mut h = away_with_an_open_item();
    Extension::set_running_jobs(&mut h.ext, &[job("subagent"), job("bash")]);
    for _ in 0..4 {
        assert_eq!(settle(&mut h), Vec::new());
    }
    Extension::set_running_jobs(&mut h.ext, &[]);
    assert_eq!(
        settle(&mut h).len(),
        1,
        "the subagent is done and the item is still open"
    );
    Extension::set_usage_waiting(&mut h.ext, true);
    assert_eq!(settle(&mut h), Vec::new());
    Extension::set_usage_waiting(&mut h.ext, false);
    assert_eq!(settle(&mut h).len(), 1);
}

/// A command in the background can be a server that never ends: waiting for it would lose the night, so the agent is asked, but
/// not again while the list stays as it is.
#[test]
fn a_command_in_the_background_holds_the_run_after_one_question() {
    let mut h = away_with_an_open_item();
    Extension::set_running_jobs(&mut h.ext, &[job("bash")]);
    let asked = settle(&mut h);
    assert_eq!(asked.len(), 1);
    assert!(asked[0].0.contains("- job-1 (bash): what runs"), "{asked:?}");
    assert!(asked[0].0.contains("end your turn: a result wakes you"), "{asked:?}");
    for _ in 0..4 {
        assert_eq!(settle(&mut h), Vec::new(), "it waits for the command");
    }
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "a", TodoStatus::Done), item(2, "b", TodoStatus::Pending)],
    });
    assert_eq!(settle(&mut h).len(), 1, "the list moved");
    Extension::set_running_jobs(&mut h.ext, &[]);
    let after = settle(&mut h);
    assert_eq!(after.len(), 1, "nothing runs any more");
    assert!(!after[0].0.contains("in the background"), "{after:?}");
}

/// A plan waits for the user's approval with no end: the night was lost.
#[test]
fn a_plan_is_not_put_to_a_user_who_is_away() {
    let mut h = Harness::new();
    let call = json!({"toolCallId": "c", "toolName": "propose_plan", "input": {"plan": "x"}});
    assert_eq!(
        h.event(EventName::ToolCall, call.clone()),
        Value::Null,
        "the user is here"
    );
    h.command("");
    let answer = h.event(EventName::ToolCall, call);
    assert_eq!(answer["block"], json!(true));
    let reason = answer["reason"].as_str().expect("a reason");
    assert!(reason.contains("nobody can approve a plan"), "{reason}");
    let read = json!({"toolCallId": "c", "toolName": "read", "input": {}});
    assert_eq!(h.event(EventName::ToolCall, read), Value::Null);
}

/// Without `away.watchRepos` the commits in the session's folder count as progress; the folder was never given.
#[test]
fn a_commit_in_the_sessions_folder_is_progress() {
    let dir = tempfile::tempdir().expect("a folder");
    let git = |args: &[&str]| {
        let done = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .expect("git");
        assert!(done.status.success(), "{done:?}");
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "--no-verify", "-m", "one"]);
    let mut h = Harness::new();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "a", TodoStatus::Pending)],
    });
    Extension::set_session(&mut h.ext, &json!({"id": null, "file": null, "cwd": dir.path()}));
    h.command("");
    h.take();
    git(&["commit", "-q", "--allow-empty", "--no-verify", "-m", "two"]);
    set_now(T0 + 40.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    set_now(T0 + 60.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    assert_eq!(sends(&h.take()), Vec::new(), "it committed 20 min ago");
    set_now(T0 + 86.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    assert_eq!(sends(&h.take()).len(), 1, "nothing since");
}

#[test]
fn an_aborted_run_is_not_nudged() {
    let mut h = Harness::new();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "a", TodoStatus::Pending)],
    });
    h.command("");
    h.take();
    h.event(EventName::AgentSettled, json!({"aborted": true}));
    assert_eq!(sends(&h.take()), Vec::new());
}

#[test]
fn is_blocked_is_only_the_blocked_status() {
    for status in [TodoStatus::Pending, TodoStatus::InProgress, TodoStatus::Done] {
        assert!(!is_blocked(&item(1, "x", status)), "{status:?}");
    }
    assert!(is_blocked(&item(1, "x", TodoStatus::Blocked)));
}

#[test]
fn stall_due_at_exactly_the_stall_interval_is_true() {
    let wd = Watchdog {
        signals: vec![(
            "git".into(),
            Signal {
                value: "v".into(),
                changed_at: T0,
            },
        )],
        last_stall_at: Some(T0),
        ..Default::default()
    };
    assert!(stall_due(&wd, T0 + MINUTE, MINUTE, true), "exactly one interval is due");
    assert!(!stall_due(&wd, T0 + MINUTE - 1.0, MINUTE, true));
    assert!(
        !stall_due(&wd, T0 + MINUTE, MINUTE, false),
        "no planned work is not due"
    );
}

#[test]
fn a_resting_away_ignores_the_same_list_until_it_changes() {
    let mut h = Harness::new();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "a", TodoStatus::Pending)],
    });
    h.command("");
    h.take();
    for _ in 0..3 {
        h.event(EventName::AgentSettled, json!({"aborted": false}));
        h.take();
    }
    let events = &h.ext.st.as_ref().expect("away on").events;
    assert!(
        events
            .iter()
            .any(|e| matches!(e.kind, EventKind::Stalled) && e.text.starts_with("stopped nudging")),
        "{events:?}"
    );
    h.event(EventName::AgentSettled, json!({"aborted": false}));
    assert_eq!(sends(&h.take()), Vec::new(), "the same list while resting is silent");
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "a", TodoStatus::Pending), item(2, "b", TodoStatus::Pending)],
    });
    h.event(EventName::AgentSettled, json!({"aborted": false}));
    assert_eq!(sends(&h.take()).len(), 1, "a changed list wakes the nudge");
}

#[test]
fn the_watchdog_reminds_once_the_quiet_time_reaches_the_stall_limit() {
    let mut h = Harness::new();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "build", TodoStatus::InProgress)],
    });
    h.command("");
    h.take();
    set_now(T0 + 44.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    assert!(sends(&h.take()).is_empty(), "44 min is under the 45 min limit");
    set_now(T0 + 46.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    let sent = sends(&h.take());
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0]
            .0
            .starts_with("No progress for 46 min. Do not just acknowledge notices."),
        "{}",
        sent[0].0
    );
    assert!(sent[0].0.contains("- todo list: changed 46 min ago"));
    assert!(sent[0].1);
    // The next reminder waits another full limit, and the wording escalates.
    set_now(T0 + 60.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    assert_eq!(sends(&h.take()), Vec::new());
    set_now(T0 + 92.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    let second = sends(&h.take());
    eprintln!(
        "DEBUG wd={:?} st={:?}",
        h.ext.wd,
        h.ext.st.as_ref().map(|s| s.events.len())
    );
    assert!(
        second[0].0.starts_with("Second stall: no progress for 92 min"),
        "{}",
        second[0].0
    );
}

#[test]
fn a_watch_path_added_during_the_session_is_read_on_the_next_look() {
    let dir = tempfile::tempdir().expect("tempdir");
    let user = dir.path().join("user-settings.json");
    // No subagent folders: the machine's own run folders must not count (the harness does the same).
    std::fs::write(&user, json!({"away": {"watchSubagentDirs": []}}).to_string()).expect("user settings");
    let watched = dir.path().join("watched");
    std::fs::create_dir(&watched).expect("watched folder");
    std::fs::write(watched.join("notes.md"), "notes").expect("a file");
    let mut h = Harness::new();
    h.ext.cfg_files = ConfigFiles::at(dir.path().join("config.json"), user.clone());
    h.ext.cfg = h.ext.cfg_files.read();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "build", TodoStatus::InProgress)],
    });
    h.command("");
    h.take();
    assert_eq!(h.ext.cfg.watch_paths, Vec::<String>::new());
    // The operator adds the folder while away: the next watchdog look reads the file again and watches the folder.
    std::fs::write(
        &user,
        json!({"away": {"watchSubagentDirs": [], "watchPaths": [watched.to_string_lossy()]}}).to_string(),
    )
    .expect("user settings");
    set_now(T0 + 5.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    assert_eq!(h.ext.cfg.watch_paths, vec![watched.to_string_lossy().into_owned()]);
    assert!(
        h.ext
            .wd
            .signals
            .iter()
            .any(|(label, _)| label.starts_with("files under")),
        "{:?}",
        h.ext.wd.signals
    );
}

/// A running background job of the session, its files at `logs`.
fn running_job(id: &str, logs: Vec<std::path::PathBuf>) -> RunningJob {
    RunningJob {
        id: id.into(),
        tool: "bash".into(),
        summary: "Moved to background as job after 30s; it keeps running.".into(),
        logs,
    }
}

#[test]
fn a_running_job_whose_log_grows_is_progress_and_is_listed_before_a_restart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join("job-1.log");
    std::fs::write(&log, "building\n").expect("log");
    let mut h = Harness::new();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "build", TodoStatus::InProgress)],
    });
    h.ext.set_running_jobs(&[running_job("job-1", vec![log.clone()])]);
    h.command("");
    h.take();
    // The job writes at 40 min: that is progress, so the 46-minute look is still inside the stall limit.
    set_now(T0 + 40.0 * MINUTE);
    std::fs::write(&log, "building\nstep 2 done\n").expect("log");
    h.with_cx(PortedExt::tick);
    set_now(T0 + 46.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    assert_eq!(sends(&h.take()), Vec::new(), "the growing log counts as progress");
    // Quiet for 46 minutes after its last growth: the reminder lists the running job before the wording.
    set_now(T0 + 86.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    let sent = sends(&h.take());
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0]
            .0
            .starts_with("Running background jobs (1):\n- job-1 (bash): Moved to background"),
        "{}",
        sent[0].0
    );
    assert!(sent[0].0.contains("No progress for 46 min."), "{}", sent[0].0);
    assert!(
        sent[0].0.contains("- background job job-1: changed 46 min ago"),
        "{}",
        sent[0].0
    );
}

#[test]
fn a_finished_job_is_no_longer_watched() {
    let mut h = Harness::new();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "build", TodoStatus::InProgress)],
    });
    h.ext.set_running_jobs(&[running_job("job-1", Vec::new())]);
    h.command("");
    h.take();
    assert!(
        h.ext
            .wd
            .signals
            .iter()
            .any(|(label, _)| label == "background job job-1")
    );
    h.ext.set_running_jobs(&[]);
    h.with_cx(PortedExt::tick);
    assert!(
        !h.ext
            .wd
            .signals
            .iter()
            .any(|(label, _)| label.starts_with("background job"))
    );
}

#[test]
fn a_failing_model_provider_is_named_instead_of_no_progress() {
    let mut h = Harness::new();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "build", TodoStatus::InProgress)],
    });
    h.command("");
    h.take();
    let failed = json!({"role": "assistant", "content": [], "stopReason": "error",
        "errorMessage": "401 invalid_grant: OAuth token expired\nsee the login"});
    set_now(T0 + 1.0 * MINUTE);
    h.event(EventName::MessageEnd, json!({"message": failed}));
    set_now(T0 + 2.0 * MINUTE);
    h.event(EventName::MessageEnd, json!({"message": failed}));
    set_now(T0 + 46.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    let sent = sends(&h.take());
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0].0.starts_with(
            "The model provider is failing: 401 invalid_grant: OAuth token expired. 2 request(s) in a row have failed since 22:14 UTC"
        ),
        "{}",
        sent[0].0
    );
    assert!(!sent[0].0.contains("No progress"), "{}", sent[0].0);
    assert!(
        h.ext
            .st
            .as_ref()
            .is_some_and(|st| st.events.iter().any(
                |e| e.text == "the model provider is failing: 401 invalid_grant: OAuth token expired (reminder 1)"
            )),
        "the report names the provider too"
    );
    // A reply that does not fail means the provider answered: the next reminder is the stall wording again.
    set_now(T0 + 50.0 * MINUTE);
    h.event(
        EventName::MessageEnd,
        json!({"message": {"role": "assistant", "content": [{"type": "text", "text": "ok"}], "stopReason": "stop"}}),
    );
    set_now(T0 + 92.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    let second = sends(&h.take());
    assert!(
        second[0].0.starts_with("Second stall: no progress for 92 min"),
        "{}",
        second[0].0
    );
}

#[test]
fn a_todo_change_is_progress_and_restarts_the_clock() {
    let mut h = Harness::new();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "build", TodoStatus::InProgress)],
    });
    h.command("");
    h.take();
    set_now(T0 + 40.0 * MINUTE);
    // One item stays open: with none, no reminder is due whatever the clock says.
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "build", TodoStatus::Done), item(2, "test", TodoStatus::Pending)],
    });
    h.with_cx(PortedExt::tick);
    set_now(T0 + 60.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    assert!(
        sends(&h.take()).is_empty(),
        "the list changed 20 min ago: not stalled yet"
    );
    set_now(T0 + 86.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    assert_eq!(sends(&h.take()).len(), 1, "46 min after the change");
}

#[test]
fn the_usage_limit_holds_the_clock() {
    let mut h = Harness::new();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "build", TodoStatus::Pending)],
    });
    h.command("");
    h.take();
    Extension::set_usage_waiting(&mut h.ext, true);
    set_now(T0 + 50.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    assert_eq!(sends(&h.take()), Vec::new());
    Extension::set_usage_waiting(&mut h.ext, false);
    set_now(T0 + 80.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    assert!(
        sends(&h.take()).is_empty(),
        "the clock restarted at the last held tick, 30 min ago"
    );
}

/// The host's word (`Extension::set_usage_waiting`, before each tick): an agent that waits five hours for its provider gets
/// no reminder to restart or cancel healthy work, and the first one after it counts from the end of the wait.
#[test]
fn an_agent_that_waits_for_its_provider_is_not_reminded() {
    let mut h = Harness::new();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "build", TodoStatus::Pending)],
    });
    h.command("");
    h.take();
    let mut minute = 0.0;
    while minute < 300.0 {
        minute += 5.0;
        set_now(T0 + minute * MINUTE);
        Extension::set_usage_waiting(&mut h.ext, true);
        h.with_cx(PortedExt::tick);
        assert_eq!(sends(&h.take()), Vec::new(), "minute {minute}");
    }
    Extension::set_usage_waiting(&mut h.ext, false);
    set_now(T0 + 340.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    assert!(sends(&h.take()).is_empty(), "40 min after the wait");
    set_now(T0 + 346.0 * MINUTE);
    h.with_cx(PortedExt::tick);
    assert_eq!(sends(&h.take()).len(), 1, "a real stall is told again");
}

#[test]
fn a_flood_of_short_replies_brings_the_reminder_forward() {
    let mut h = Harness::new();
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "build", TodoStatus::Pending)],
    });
    h.command("");
    h.take();
    let notice = json!({"role": "user", "content": "Subagent needs attention: run 3"});
    let ack = json!({"role": "assistant", "content": [{"type": "text", "text": "ok"}]});
    let mut reminded = false;
    for _ in 0..10 {
        h.event(EventName::MessageEnd, json!({"message": notice.clone()}));
        h.event(EventName::MessageEnd, json!({"message": ack.clone()}));
        reminded |= !sends(&h.take()).is_empty();
    }
    assert!(reminded, "the tenth short reply sends the reminder");
}

#[test]
fn a_long_reply_or_a_tool_call_does_not_count_as_a_short_reply() {
    let mut h = Harness::new();
    h.command("");
    h.take();
    h.event(
        EventName::MessageEnd,
        json!({"message": {"role": "user", "content": "Subagent needs attention"}}),
    );
    let with_tool = json!({"role": "assistant", "content": [{"type": "toolCall", "name": "bash"}]});
    h.event(EventName::MessageEnd, json!({"message": with_tool}));
    assert_eq!(h.ext.wd.short_replies, 0);
    h.event(
        EventName::MessageEnd,
        json!({"message": {"role": "assistant", "content": "x".repeat(120)}}),
    );
    assert_eq!(h.ext.wd.short_replies, 0);
}

#[test]
fn the_dialog_hook_records_a_cancelled_dialog_while_away() {
    let mut h = Harness::new();
    h.ext.record_dialog("select", Some("Pick one\nsecond line"));
    assert!(!h.ext.dialog_hook_active());
    h.command("");
    h.take();
    h.ext.record_dialog("confirm", Some("Delete it?"));
    h.event(EventName::Input, json!({"text": "back", "source": "interactive"}));
    let report_text = notices(&h.take()).remove(0);
    assert!(report_text.contains("confirm \"Delete it?\": cancelled (the safe answer)"));
}

#[test]
fn the_tool_definition_and_result_keep_the_schema_shape() {
    let def = PortedExt::afk_tool_definition();
    assert_eq!(def["name"], json!("afk"));
    assert_eq!(def["parameters"]["properties"]["note"]["type"], json!("string"));
    assert!(def["parameters"].get("required").is_none(), "the note is optional");
    let mut h = Harness::new();
    let result = h.with_cx(PortedExt::afk_tool);
    assert!(
        result["content"][0]["text"]
            .as_str()
            .is_some_and(|t| t.starts_with("Away mode is on.\n"))
    );
    let again = h.with_cx(PortedExt::afk_tool);
    assert!(
        again["content"][0]["text"]
            .as_str()
            .is_some_and(|t| t.starts_with("Away mode was already on.\n"))
    );
}

#[test]
fn js_numbers_print_like_string_of_number() {
    assert_eq!(js_num(0.5), "0.5");
    assert_eq!(js_num(-0.0), "0");
    assert_eq!(js_num(1e15), "1000000000000000");
    assert_eq!(js_num(1e-6), "0.000001");
    assert_eq!(js_num(1e21), "1e+21", "JS prints exponent form from 1e21");
    assert_eq!(js_num(1.5e-7), "1.5e-7", "and below 1e-6");
}

#[test]
fn js_truthiness_of_json_values() {
    assert!(!js_truthy(&json!(null)));
    assert!(!js_truthy(&json!(false)));
    assert!(!js_truthy(&json!(0)));
    assert!(js_truthy(&json!(5)));
    assert!(!js_truthy(&json!("")));
    assert!(js_truthy(&json!("0")));
    assert!(js_truthy(&json!([])));
    assert!(js_truthy(&json!({})));
}

#[test]
fn only_a_subagent_notice_text_is_a_subagent_notice() {
    assert!(is_subagent_notice("Subagent needs attention: run 3"));
    assert!(is_subagent_notice("  Subagent needs attention"));
    assert!(is_subagent_notice("the pi_subagents_notice tag"));
    assert!(!is_subagent_notice("an ordinary note about the subagent"));
}

#[test]
fn a_stall_reminder_lists_short_replies_and_failures_only_when_there_are_some() {
    let quiet = stall_text(1, 12.0, &[], 0, &[]);
    assert!(!quiet.contains("short reply"));
    assert!(!quiet.contains("Failure words"));
    let busy = stall_text(1, 12.0, &[], 2, &["timeout".to_string()]);
    assert!(busy.contains("Notices answered with a short reply in a row: 2."));
    assert!(busy.contains("Failure words in the newest subagent outputs:"));
    assert!(busy.contains("- timeout"));
}

#[test]
fn failure_lines_are_read_from_every_file_up_to_the_cap() {
    let two = failure_lines(&[("a".into(), "an Error one".into()), ("b".into(), "an Error two".into())]);
    assert_eq!(two, vec!["a: an Error one".to_string(), "b: an Error two".to_string()]);
    let many = failure_lines(&[("c".into(), "Error 1\nError 2\nError 3\nError 4".into())]);
    assert_eq!(many.len(), 3, "at most MAX_FAILURE_LINES");
}

#[test]
fn unknown_commands_and_events_do_nothing() {
    let mut h = Harness::new();
    assert!(h.with_cx(|ext, cx| ext.command("nope", "", cx)).is_none());
    assert!(h.event(EventName::SessionShutdown, json!({})).is_null());
    assert!(h.event(EventName::TurnStart, json!({})).is_null());
    assert!(!h.ext.dialog_hook_active());
}

#[test]
fn js_number_follows_number_coercion() {
    assert_eq!(js_number(&json!(" 12 ")), 12.0);
    assert_eq!(js_number(&json!("")), 0.0);
    assert!(js_number(&json!("abc")).is_nan());
    assert_eq!(js_number(&json!(null)), 0.0);
    assert_eq!(js_number(&json!(true)), 1.0);
    assert_eq!(js_number(&json!([])), 0.0);
    assert!(js_number(&json!([true])).is_nan());
    assert!(js_number(&json!({})).is_nan());
    assert_eq!(js_number(&json!("Infinity")), f64::INFINITY);
    assert!(js_number(&json!("inf")).is_nan(), "JS does not read `inf`");
    assert_eq!(js_number(&json!([5])), 5.0, "a one-item array is its item's number");
    assert_eq!(js_number(&json!(["7"])), 7.0);
    assert_eq!(js_number(&json!([null])), 0.0);
}

#[test]
fn js_numbers_print_like_js() {
    assert_eq!(js_num(45.0), "45");
    assert_eq!(js_num(f64::INFINITY), "Infinity");
    assert_eq!(js_num(f64::NAN), "NaN");
    assert_eq!(js_num(-3.0), "-3");
}

#[test]
fn hhmm_is_the_utc_clock_time() {
    assert_eq!(hhmm(0.0), "00:00");
    assert_eq!(hhmm(5.0 * 3_600_000.0 + 7.0 * MINUTE + 999.0), "05:07");
    assert_eq!(hhmm(T0), "22:13");
}

#[test]
fn failure_words_match_as_the_watchdog_reads_them() {
    let lines = failure_lines(&[(
        "run-1/output-1.log".to_string(),
        "fine\nan Error happened\nterror in the name\nno errors here? yes: errors\nnot blocked-by-design? it is BLOCKED\n".to_string(),
    )]);
    assert_eq!(
        lines,
        vec![
            "run-1/output-1.log: not blocked-by-design? it is BLOCKED".to_string(),
            "run-1/output-1.log: no errors here? yes: errors".to_string(),
            "run-1/output-1.log: an Error happened".to_string(),
        ]
    );
    assert_eq!(
        failure_lines(&[("x".into(), "terror and errorsx and time-outs".into())]),
        Vec::<String>::new()
    );
}

/// Away on with some history: a nudge, a cancelled dialog, a stall reminder, and a todo list whose fingerprint did
/// not change once.
fn away_with_history() -> Harness {
    let mut h = Harness::new();
    h.command("gone to bed");
    h.ext.set_todo_list(TodoState {
        items: vec![item(1, "the parser fix", TodoStatus::InProgress)],
    });
    h.event(EventName::AgentSettled, json!({}));
    h.ext.record_dialog("confirm", Some("Delete it?"));
    h.with_cx(PortedExt::remind);
    h.event(EventName::AgentSettled, json!({}));
    h.take();
    h
}

#[test]
fn the_snapshot_carries_away_on_since_the_events_and_the_counters() {
    let h = away_with_history();
    let snapshot = h.ext.carried_state().expect("away is on: there is state to carry");
    assert_eq!(snapshot["since"], json!(T0));
    let kinds: Vec<&str> = snapshot["events"]
        .as_array()
        .expect("events")
        .iter()
        .filter_map(|e| e["kind"].as_str())
        .collect();
    assert!(kinds.contains(&"dialog"), "{kinds:?}");
    assert!(kinds.contains(&"nudge"), "{kinds:?}");
    assert!(kinds.contains(&"watchdog"), "{kinds:?}");
    assert_eq!(snapshot["stall"]["unchanged"], json!(1));
    assert_eq!(snapshot["watchdog"]["stalls"], json!(1));
    assert_eq!(snapshot["askedForList"], json!(false));
}

#[test]
fn away_off_carries_an_explicit_off_state() {
    let mut h = Harness::new();
    assert_eq!(h.ext.carried_state().map(|s| s["awayOff"].clone()), Some(json!(true)));
    h.command("");
    assert_eq!(h.ext.carried_state().map(|s| s["awayOff"].clone()), Some(json!(false)));
    h.command("off");
    let pending = h.ext.carried_state().expect("away off carries its state");
    assert_eq!(pending["awayOff"], json!(true));
    assert!(
        pending["reportNotice"].is_string(),
        "the report until the agent has it: {pending}"
    );
    let notice = json!({"role": "custom", "customType": "system_notice", "content": h.ext.report_notice.clone()});
    h.event(EventName::MessageEnd, json!({"message": notice}));
    let delivered = h
        .ext
        .carried_state()
        .expect("away off and delivered still carries the off state");
    assert_eq!(delivered["awayOff"], json!(true));
    assert_eq!(delivered["reportNotice"], Value::Null, "delivered: no report to carry");
}

/// The report reaches the agent as a notice, and stays pending until the notice is a message: a restart before that
/// carries it, and the new engine sends it once at its session start.
#[test]
fn the_report_waits_for_the_agent_across_a_restart_and_is_sent_once() {
    let mut h = Harness::new();
    h.command("");
    h.take();
    h.command("off");
    let sent = system_notices(&h.take());
    assert_eq!(sent.len(), 1, "one report");
    let carried = h.ext.carried_state().expect("the unsent report is carried");

    let mut new = Harness::new();
    new.ext.restore_carried(&carried);
    assert_eq!(
        new.ext.carried_state(),
        Some(carried.clone()),
        "still pending in the new engine"
    );
    new.event(EventName::SessionStart, json!({}));
    assert_eq!(system_notices(&new.take()), sent, "sent once at the session start");

    // The notice is a message now: the message_end clears it, so the next restart carries nothing.
    let notice = json!({"role": "custom", "customType": "system_notice", "content": sent[0]});
    new.event(EventName::MessageEnd, json!({"message": notice}));
    assert_eq!(
        new.ext.carried_state().map(|s| s["awayOff"].clone()),
        Some(json!(true)),
        "delivered: the off state, with no report"
    );
    new.event(EventName::SessionStart, json!({}));
    assert!(system_notices(&new.take()).is_empty(), "not sent again");
}

/// The report is cleared only by its own notice: another message with the same text is not the report.
#[test]
fn another_message_does_not_clear_the_pending_report() {
    let mut h = Harness::new();
    h.command("");
    h.command("off");
    h.take();
    let report = h.ext.report_notice.clone().expect("pending");
    h.event(
        EventName::MessageEnd,
        json!({"message": {"role": "user", "content": &report}}),
    );
    assert_eq!(h.ext.report_notice.as_deref(), Some(report.as_str()));
}

#[test]
fn the_restored_state_is_away_on_with_the_same_since_events_and_counters() {
    let old = away_with_history();
    let snapshot = old.ext.carried_state().expect("away is on");
    let before = &old.ext.wd;

    // The engine that took the session over: a fresh instance, away off, given the state.
    let mut new = Harness::new();
    assert_eq!(new.ext.carried_state().map(|s| s["awayOff"].clone()), Some(json!(true)));
    new.ext.restore_carried(&snapshot);
    assert!(new.ext.carried_state().is_some(), "away is on again");
    assert_eq!(new.ext.st.as_ref().map(|st| st.since), Some(T0), "the same since");
    assert_eq!(&new.ext.wd, before, "the watchdog keeps counting");
    assert!(new.ext.dialog_hook_active());
    let restored = new.ext.carried_state().expect("away is on");
    assert_eq!(
        restored["events"].as_array().map(Vec::len),
        snapshot["events"].as_array().map(Vec::len)
    );

    // The session start after the restore puts the same footer line back: `afk since 22:13 UTC`.
    let effects = new.take();
    assert!(
        effects.is_empty(),
        "the restore queues nothing: SessionStart sets the status"
    );
    new.event(EventName::SessionStart, json!({}));
    let status = new.take().into_iter().find_map(|e| match e {
        Effect::SetStatus { text, .. } => text,
        _ => None,
    });
    assert_eq!(status.as_deref(), Some("afk since 22:13 UTC"));
}

#[test]
fn the_report_of_a_restarted_away_run_counts_both_engines() {
    let old = away_with_history();
    let snapshot = old.ext.carried_state().expect("away is on");

    let mut new = Harness::new();
    new.ext.restore_carried(&snapshot);
    // The new engine's own work: a nudge and the host's restart event.
    new.event(EventName::AgentSettled, json!({}));
    new.with_cx(|ext, cx| ext.note("restart", "engine restarted aaa -> bbb (the parser fix)", cx));
    new.take();

    // The operator types when they are back: the report counts what both engines did.
    new.event(EventName::Input, json!({"text": "back", "source": "interactive"}));
    let effects = new.take();
    let report = system_notices(&effects)
        .into_iter()
        .find(|text| text.starts_with("Away mode off"))
        .expect("the report is sent");
    assert!(report.contains("What the engine did while you were away:"), "{report}");
    assert!(
        report.contains("engine restarted aaa -> bbb (the parser fix)"),
        "{report}"
    );
    let nudges: u32 = report
        .split("Reminders sent to keep going: ")
        .nth(1)
        .and_then(|rest| rest.split('.').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    assert!(nudges >= 2, "the old engine's nudges and the new one's: {report}");
    assert!(!new.ext.dialog_hook_active(), "away is off again");
}

#[test]
fn the_host_notes_enter_the_report_only_while_away_and_a_failed_restart_wakes_the_agent() {
    let mut h = Harness::new();
    h.event(EventName::SessionStart, json!({}));
    h.take();
    // Away off: the note is not away's to record, and nothing starts a turn.
    h.with_cx(|ext, cx| ext.note("restart_failed", "restart failed: exec: no such file", cx));
    assert_eq!(h.take(), Vec::<Effect>::new());
    assert_eq!(h.ext.carried_state().map(|s| s["awayOff"].clone()), Some(json!(true)));
    h.command("");
    h.take();
    h.with_cx(|ext, cx| ext.note("restart", "engine restarted aaa -> bbb", cx));
    assert_eq!(h.take(), Vec::<Effect>::new(), "a restart that worked needs no message");
    h.with_cx(|ext, cx| ext.note("restart_failed", "restart failed: exec: no such file", cx));
    let sends = sends(&h.take());
    assert_eq!(sends.len(), 1, "the agent is woken: {sends:?}");
    assert!(sends[0].0.contains("restart failed: exec: no such file"), "{sends:?}");
    assert!(sends[0].0.contains("Go on with the work"), "{sends:?}");
    assert!(sends[0].1, "it starts a turn");
}

#[test]
fn a_state_of_another_build_is_read_what_this_one_knows() {
    let mut h = Harness::new();
    // A newer build's snapshot: a field this one does not know, an event kind it does not know, no watchdog.
    h.ext.restore_carried(&json!({
        "since": T0,
        "events": [
            {"at": T0, "kind": "nudge", "text": "1 open: #1 the parser fix"},
            {"at": T0, "kind": "holodeck", "text": "from a later build"},
        ],
        "askedForList": true,
        "stall": {"fingerprint": "1:in_progress:the parser fix", "unchanged": 1},
        "alsoNewer": [1, 2, 3],
    }));
    assert!(h.ext.carried_state().is_some(), "the state this build knows is used");
    let st = h.ext.st.as_ref().expect("away on");
    assert_eq!(st.events.len(), 1, "the unknown kind is dropped, not invented");
    assert!((st.since - T0).abs() < f64::EPSILON);
    assert_eq!(st.engine.stall().unchanged(), 1);
    assert_eq!(h.ext.wd, Watchdog::default(), "no watchdog in the state");
    // A value that is not a snapshot at all leaves away off.
    let mut fresh = Harness::new();
    fresh.ext.restore_carried(&json!("not a snapshot"));
    assert_eq!(
        fresh.ext.carried_state().map(|s| s["awayOff"].clone()),
        Some(json!(true))
    );
}

/// The data of every away-activation entry, in order.
fn activations(effects: &[Effect]) -> Vec<Value> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::AppendEntry { entry_type, data } if entry_type == crate::AWAY_ACTIVATION_ENTRY => {
                Some(data.clone())
            }
            _ => None,
        })
        .collect()
}

fn source_of(activation: &Value) -> &str {
    activation.get("source").and_then(Value::as_str).unwrap_or_default()
}

#[test]
fn an_inline_afk_records_its_source_and_quotes_only_its_own_note() {
    let mut h = Harness::new();
    h.with_cx(|ext, cx| ext.command(crate::AFK_INLINE_COMMAND, "fix the build\nprivate second line", cx));
    let effects = h.take();
    let acts = activations(&effects);
    assert_eq!(acts.len(), 1, "one activation record");
    assert_eq!(source_of(&acts[0]), "inline-token");
    assert!(acts[0]["by"].as_str().unwrap().contains("inline /afk token"));
    assert!(
        acts[0]["text"]
            .as_str()
            .unwrap()
            .starts_with("away on: source=inline-token, by ")
    );
    let sent = sends(&effects);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].0.ends_with("\nThe user said: fix the build"), "{}", sent[0].0);
    assert!(
        !sent[0].0.contains("private second line"),
        "no line past the /afk line is quoted"
    );
}

#[test]
fn a_leading_afk_records_the_command_line_and_the_tool_records_the_tool() {
    let mut h = Harness::new();
    h.command("going to bed");
    let effects = h.take();
    assert_eq!(source_of(&activations(&effects)[0]), "command-line");
    h.with_cx(PortedExt::afk_tool);
    assert!(
        activations(&h.take()).is_empty(),
        "already on: nothing is activated again"
    );
    h.with_cx(|ext, cx| ext.command("afk", "off", cx));
    h.take();
    h.with_cx(PortedExt::afk_tool);
    let effects = h.take();
    assert_eq!(source_of(&activations(&effects)[0]), "tool");
}

#[test]
fn restored_away_state_is_recorded_at_the_next_session_start() {
    let mut h = Harness::new();
    h.command("");
    let carried = h.ext.carried_state().expect("away is on");
    h.take();
    let mut next = Harness::new();
    next.ext.restore_carried(&carried);
    assert!(
        activations(&next.take()).is_empty(),
        "nothing is recorded before the session starts"
    );
    next.event(EventName::SessionStart, json!({}));
    let effects = next.take();
    let acts = activations(&effects);
    assert_eq!(acts.len(), 1);
    assert_eq!(source_of(&acts[0]), "restored");
}

/// The latch the host gives follows away mode: set while it is on, cleared when the operator turns it off.
#[test]
fn the_away_latch_follows_away_mode() {
    let mut h = Harness::new();
    let latch = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    h.ext.set_away_latch(std::sync::Arc::clone(&latch));
    assert!(!latch.load(std::sync::atomic::Ordering::SeqCst));
    h.command("");
    assert!(latch.load(std::sync::atomic::Ordering::SeqCst), "away is on");
    h.command("off");
    assert!(!latch.load(std::sync::atomic::Ordering::SeqCst), "away is off");
}
