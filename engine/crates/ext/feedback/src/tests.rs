//! Unit tests of every branch. There is no replay fixture: replay-node.mjs has no line form for a tool call, so the
//! tool body is covered here only. Expectations come from `feedback/index.ts`, not from a Node run.

use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};
use spidair_ext::effect::Effect;
use spidair_ext::event::{EventName, HostEvent};
use spidair_ext::registry::{Cx, Extension};
use spidair_ext::ui_state::UiState;
use tempfile::TempDir;

use crate::report::{
    COSTS, FeedbackEntry, ListedReport, comment_body, iso_utc, issue_body, issue_title, list_text, scrub,
};
use crate::store::{path_under, read_entries};
use crate::{FeedbackConfig, PortedExt, ToolContext};

/// 2023-11-14T22:13:20.000Z
const T0: i64 = 1_700_000_000_000;

/// A token in the shape of a GitHub personal access token. Built at run time so the literal never sits in the source.
fn fake_github_token() -> String {
    format!("gh{}_{}", "p", "a".repeat(36))
}

struct Harness {
    ext: PortedExt,
    ui: UiState,
    effects: Vec<Effect>,
    dir: TempDir,
}

impl Harness {
    fn new() -> Self {
        let dir = TempDir::new().expect("temp dir");
        let file = dir.path().join("agent").join("feedback.jsonl");
        Self {
            ext: PortedExt::with_clock(|| T0).with_file(file),
            ui: UiState::default(),
            effects: Vec::new(),
            dir,
        }
    }

    /// A harness whose config names a Forgejo, so a report is also queued as an issue.
    fn with_forgejo() -> Self {
        let mut h = Self::new();
        h.ext = h.ext.with_config(FeedbackConfig {
            forgejo_url: "http://forge.test:3000".to_string(),
            ..FeedbackConfig::default()
        });
        h
    }

    fn file(&self) -> PathBuf {
        self.dir.path().join("agent").join("feedback.jsonl")
    }

    fn load(&mut self) {
        let mut cx = Cx {
            ui: &mut self.ui,
            effects: &mut self.effects,
        };
        self.ext.load(&mut cx);
    }

    fn command(&mut self, name: &str) -> Option<Value> {
        let mut cx = Cx {
            ui: &mut self.ui,
            effects: &mut self.effects,
        };
        self.ext.command(name, "", &mut cx)
    }

    fn tool(&mut self, params: &Value) -> Value {
        let mut cx = Cx {
            ui: &mut self.ui,
            effects: &mut self.effects,
        };
        self.ext.feedback_tool(params, &ctx(), &mut cx)
    }

    fn event(&mut self, name: EventName, payload: Value) -> Value {
        let event = HostEvent::new(name, payload);
        let mut cx = Cx {
            ui: &mut self.ui,
            effects: &mut self.effects,
        };
        self.ext.on_event(&event, &mut cx)
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn lines(&self) -> Vec<Value> {
        fs::read_to_string(self.file())
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).expect("valid JSON line"))
            .collect()
    }

    fn write_lines(&self, lines: &[&str]) {
        fs::create_dir_all(self.file().parent().expect("parent")).expect("dir");
        fs::write(self.file(), format!("{}\n", lines.join("\n"))).expect("write");
    }
}

fn ctx() -> ToolContext {
    ToolContext {
        session: "/s/one.jsonl".to_string(),
        model: Some("m-1".to_string()),
        cwd: "/w".to_string(),
    }
}

fn args(target: &str, cost: &str, note: &str) -> Value {
    json!({ "target": target, "cost": cost, "note": note })
}

/// The text of the one notice in `effects`. The first command call also pushes the registrations, so others are skipped.
fn notify_message(effects: &[Effect]) -> String {
    let notices: Vec<&Effect> = effects.iter().filter(|e| matches!(e, Effect::Notify { .. })).collect();
    match notices.as_slice() {
        [Effect::Notify { level, message }] => {
            assert_eq!(level, "info");
            message.clone()
        }
        other => panic!("expected one notify, got {other:?}"),
    }
}

fn ok_text(text: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "details": {}, "isError": false })
}

// ---- load and registration -------------------------------------------------------------------------------

#[test]
fn load_registers_the_tool_and_the_command_once() {
    let mut h = Harness::new();
    h.load();
    h.load();
    assert_eq!(
        h.take_effects(),
        vec![
            Effect::RegisterTool {
                name: "feedback".to_string()
            },
            Effect::RegisterCommand {
                name: "feedback".to_string()
            },
        ]
    );
}

#[test]
fn the_first_event_loads_the_registrations() {
    let mut h = Harness::new();
    let answer = h.event(EventName::SessionStart, Value::Null);
    assert!(answer.is_null(), "handlers give no answer");
    assert!(matches!(h.effects.first(), Some(Effect::RegisterTool { .. })));
}

#[test]
fn handles_only_session_start_and_tool_result() {
    let ext = PortedExt::new();
    let handled: Vec<EventName> = EventName::ALL.into_iter().filter(|name| ext.handles(*name)).collect();
    assert_eq!(handled, [EventName::SessionStart, EventName::ToolResult]);
    assert_eq!(ext.name(), "feedback");
}

#[test]
fn tool_definition_matches_the_schema() {
    let def = PortedExt::tool_definition();
    assert_eq!(def["name"], "feedback");
    assert_eq!(def["parameters"]["required"], json!(["target", "cost", "note"]));
    assert_eq!(def["parameters"]["properties"]["cost"]["enum"], json!(COSTS));
}

// ---- the tool: arguments, rate limit, record, issue ------------------------------------------------------

#[test]
fn invalid_arguments_are_an_error_and_count_nothing() {
    let mut h = Harness::new();
    let bad = [
        json!({ "target": "read", "cost": "tokens" }),
        json!({ "target": "read", "note": "x" }),
        json!({ "target": 3, "cost": "tokens", "note": "x" }),
        args("read", "money", "x"),
        json!("not an object"),
    ];
    for params in &bad {
        let answer = h.tool(params);
        assert_eq!(answer["isError"], true, "{params}");
    }
    assert_eq!(h.take_effects(), Vec::new());
    assert!(!h.file().exists());
    // Nothing was counted, so three good calls still go through.
    for _ in 0..3 {
        assert_eq!(h.tool(&args("read", "time", "slow")), ok_text("noted"));
    }
}

#[test]
fn a_valid_call_appends_a_line_and_queues_one_issue() {
    let mut h = Harness::with_forgejo();
    let answer = h.tool(&args("Read Tool", "tokens", "wasted tokens on a retry"));
    assert_eq!(answer, ok_text("noted"));

    let lines = h.lines();
    assert_eq!(lines.len(), 1);
    let line = &lines[0];
    assert_eq!(line["ts"], "2023-11-14T22:13:20.000Z");
    assert_eq!(line["session"], "/s/one.jsonl");
    assert_eq!(line["model"], "m-1");
    assert_eq!(line["cwd"], "/w");
    assert_eq!(
        line["target"], "Read Tool",
        "target is kept as given (only secrets are scrubbed)"
    );
    assert_eq!(line["cost"], "tokens");
    assert_eq!(line["note"], "wasted tokens on a retry");
    assert!(line.get("lastToolCallId").is_none());

    let entry = FeedbackEntry {
        ts: "2023-11-14T22:13:20.000Z".to_string(),
        session: "/s/one.jsonl".to_string(),
        model: "m-1".to_string(),
        cwd: "/w".to_string(),
        target: "Read Tool".to_string(),
        cost: "tokens".to_string(),
        note: "wasted tokens on a retry".to_string(),
        last_tool_call_id: None,
    };
    assert_eq!(
        h.take_effects(),
        vec![Effect::FileIssue {
            base_url: "http://forge.test:3000".to_string(),
            repo: "y0c0ms/spidair".to_string(),
            token_file: "~/.config/spidair/forgejo-issues.token".to_string(),
            label: "feedback".to_string(),
            label_color: "#ca8a04".to_string(),
            title: "feedback: read tool".to_string(),
            body: issue_body(&entry),
            comment: comment_body(&entry),
        }]
    );
}

#[test]
fn the_issue_body_and_comment_have_the_typescript_layout() {
    let entry = FeedbackEntry {
        ts: "T".to_string(),
        session: "S".to_string(),
        model: "M".to_string(),
        cwd: "C".to_string(),
        target: "guard".to_string(),
        cost: "both".to_string(),
        note: "blocked with no hint".to_string(),
        last_tool_call_id: None,
    };
    assert_eq!(
        issue_body(&entry),
        "**Target:** guard\n**Cost:** both\n\nblocked with no hint\n\n- model: M\n- session: S\n- cwd: C\n- ts: T"
    );
    assert_eq!(
        comment_body(&entry),
        "**Cost:** both\n\nblocked with no hint\n\n- model: M\n- session: S\n- cwd: C\n- ts: T"
    );
}

#[test]
fn the_title_is_trimmed_and_lowercased() {
    assert_eq!(issue_title("  Read TOOL "), "feedback: read tool");
    assert_eq!(issue_title("guard"), "feedback: guard");
}

#[test]
fn a_missing_model_reads_as_unknown() {
    let mut h = Harness::new();
    let no_model = ToolContext { model: None, ..ctx() };
    let mut cx = Cx {
        ui: &mut h.ui,
        effects: &mut h.effects,
    };
    h.ext.feedback_tool(&args("t", "time", "n"), &no_model, &mut cx);
    assert_eq!(h.lines()[0]["model"], "unknown");
}

#[test]
fn the_session_limit_is_three_until_session_start_resets_it() {
    let mut h = Harness::with_forgejo();
    for _ in 0..3 {
        assert_eq!(h.tool(&args("t", "time", "n")), ok_text("noted"));
    }
    let limited = h.tool(&args("t", "time", "n"));
    assert_eq!(limited, ok_text("noted (limit reached)"));
    assert_eq!(h.lines().len(), 3, "the fourth call records nothing");
    assert_eq!(h.take_effects().len(), 3, "and files nothing");

    h.event(EventName::SessionStart, json!({ "reason": "new" }));
    assert_eq!(h.tool(&args("t", "time", "n")), ok_text("noted"));
    assert_eq!(h.lines().len(), 4);
}

#[test]
fn the_last_tool_call_id_is_recorded_when_present() {
    let mut h = Harness::new();
    h.event(
        EventName::ToolResult,
        json!({ "toolCallId": "call-7", "toolName": "read" }),
    );
    h.tool(&args("t", "time", "n"));
    assert_eq!(h.lines()[0]["lastToolCallId"], "call-7");
}

#[test]
fn an_empty_or_missing_tool_call_id_is_not_recorded() {
    let mut h = Harness::new();
    h.event(EventName::ToolResult, json!({ "toolCallId": "call-7" }));
    h.event(EventName::ToolResult, json!({ "toolCallId": "" }));
    h.tool(&args("t", "time", "first"));
    h.event(EventName::ToolResult, json!({}));
    h.tool(&args("t", "time", "second"));
    let lines = h.lines();
    assert!(lines[0].get("lastToolCallId").is_none(), "empty id is dropped");
    assert!(
        lines[1].get("lastToolCallId").is_none(),
        "a result with no id clears it"
    );
}

#[test]
fn secrets_in_target_and_note_are_scrubbed_before_the_write() {
    let mut h = Harness::with_forgejo();
    let token = fake_github_token();
    let note = format!("saw {token} in the output");
    h.tool(&args(&format!("tool {token}"), "both", &note));
    let raw = fs::read_to_string(h.file()).expect("file");
    assert!(!raw.contains(&token), "the token is not written");
    assert!(raw.contains("[REDACTED:"));
    let effects = h.take_effects();
    let Effect::FileIssue { body, title, .. } = &effects[0] else {
        panic!("expected a file_issue effect");
    };
    assert!(!body.contains(&token));
    assert!(!title.contains(&token));
}

#[test]
fn a_write_failure_is_an_error_and_files_nothing() {
    let dir = TempDir::new().expect("temp dir");
    // A regular file where the directory should be: create_dir_all fails.
    fs::write(dir.path().join("blocker"), "x").expect("write");
    let mut ext = PortedExt::with_clock(|| T0).with_file(dir.path().join("blocker").join("feedback.jsonl"));
    let mut ui = UiState::default();
    let mut effects = Vec::new();
    let mut cx = Cx {
        ui: &mut ui,
        effects: &mut effects,
    };
    let answer = ext.feedback_tool(&args("t", "time", "n"), &ctx(), &mut cx);
    assert_eq!(answer["isError"], true);
    assert!(
        answer["content"][0]["text"]
            .as_str()
            .is_some_and(|t| t.starts_with("feedback not saved"))
    );
    assert!(effects.is_empty(), "no issue is filed when the line is not saved");
}

#[test]
fn the_forgejo_settings_come_from_the_host_config() {
    let mut h = Harness::new();
    let file = h.file();
    h.ext = PortedExt::with_clock(|| T0)
        .with_file(file)
        .with_config(FeedbackConfig {
            forgejo_url: "http://forge.test:3000/".to_string(),
            forgejo_repo: "owner/repo".to_string(),
            forgejo_token_file: "/run/secrets/forgejo".to_string(),
        });
    h.tool(&args("t", "time", "n"));
    let effects = h.take_effects();
    let Effect::FileIssue {
        base_url,
        repo,
        token_file,
        ..
    } = &effects[0]
    else {
        panic!("expected a file_issue effect");
    };
    assert_eq!(base_url, "http://forge.test:3000", "one trailing slash is dropped");
    assert_eq!(repo, "owner/repo");
    assert_eq!(token_file, "/run/secrets/forgejo");
}

#[test]
fn the_clock_sets_the_timestamp() {
    let dir = TempDir::new().expect("temp dir");
    let mut ext = PortedExt::with_clock(|| 1_700_000_000_123).with_file(dir.path().join("f.jsonl"));
    let mut ui = UiState::default();
    let mut effects = Vec::new();
    let mut cx = Cx {
        ui: &mut ui,
        effects: &mut effects,
    };
    ext.feedback_tool(&args("t", "time", "n"), &ctx(), &mut cx);
    let raw = fs::read_to_string(dir.path().join("f.jsonl")).expect("file");
    let line: Value = serde_json::from_str(raw.trim()).expect("json");
    assert_eq!(line["ts"], "2023-11-14T22:13:20.123Z");
}

// ---- the command: /feedback ------------------------------------------------------------------------------

#[test]
fn the_command_says_no_feedback_yet_for_a_missing_file() {
    let mut h = Harness::new();
    assert_eq!(h.command("feedback"), None);
    assert_eq!(notify_message(&h.take_effects()), "No feedback yet.");
}

#[test]
fn the_command_groups_reports_by_target() {
    let mut h = Harness::new();
    h.write_lines(&[
        r#"{"target":"read","cost":"tokens"}"#,
        r#"{"target":"read","cost":"tokens"}"#,
        r#"{"target":"read","cost":"both"}"#,
        r#"{"target":"guard","cost":"time"}"#,
    ]);
    h.command("feedback");
    assert_eq!(
        notify_message(&h.take_effects()),
        "Feedback: last 4 report(s), by target\n3× read (tokens 2, both 1)\n1× guard (time 1)"
    );
}

#[test]
fn the_command_ignores_other_names() {
    let mut h = Harness::new();
    h.write_lines(&[r#"{"target":"read","cost":"tokens"}"#]);
    assert_eq!(h.command("afk"), None);
    assert!(
        !h.take_effects().iter().any(|e| matches!(e, Effect::Notify { .. })),
        "no notice for another name"
    );
}

#[test]
fn the_command_lists_only_the_last_twenty() {
    let mut h = Harness::new();
    let lines: Vec<String> = (0..25)
        .map(|i| format!(r#"{{"target":"t{i:02}","cost":"time"}}"#))
        .collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    h.write_lines(&refs);
    h.command("feedback");
    let message = notify_message(&h.take_effects());
    assert!(message.starts_with("Feedback: last 20 report(s), by target\n"));
    assert_eq!(message.lines().count(), 21);
    assert!(!message.contains("t04 "), "the oldest five are dropped");
    assert!(message.contains("t05 "));
}

#[test]
fn read_entries_skips_bad_lines_and_keeps_a_missing_cost_as_undefined() {
    let h = Harness::new();
    h.write_lines(&[
        "not json",
        "",
        r#"{"target": 3, "cost": "time"}"#,
        "null",
        r#"{"target":"a","cost":"time"}"#,
        r#"{"target":"b"}"#,
    ]);
    assert_eq!(
        read_entries(&h.file(), 20),
        vec![
            ListedReport {
                target: "a".to_string(),
                cost: "time".to_string()
            },
            ListedReport {
                target: "b".to_string(),
                cost: "undefined".to_string()
            },
        ]
    );
}

#[test]
fn list_text_sorts_by_count_then_target_and_keeps_cost_order() {
    let row = |target: &str, cost: &str| ListedReport {
        target: target.to_string(),
        cost: cost.to_string(),
    };
    let rows = vec![
        row("b", "tokens"),
        row("a", "time"),
        row("a", "tokens"),
        row("c", "both"),
        row("c", "both"),
    ];
    assert_eq!(
        list_text(&rows),
        "Feedback: last 5 report(s), by target\n2× a (time 1, tokens 1)\n2× c (both 2)\n1× b (tokens 1)"
    );
    assert_eq!(list_text(&[]), "No feedback yet.");
}

// ---- the store, the clock and the scrub ------------------------------------------------------------------

#[test]
fn the_entry_keys_are_in_the_typescript_order() {
    let entry = FeedbackEntry {
        ts: "T".to_string(),
        session: "S".to_string(),
        model: "M".to_string(),
        cwd: "C".to_string(),
        target: "t".to_string(),
        cost: "time".to_string(),
        note: "n".to_string(),
        last_tool_call_id: None,
    };
    assert_eq!(
        serde_json::to_string(&entry).expect("json"),
        r#"{"ts":"T","session":"S","model":"M","cwd":"C","target":"t","cost":"time","note":"n"}"#
    );
    let with_id = FeedbackEntry {
        last_tool_call_id: Some("id".to_string()),
        ..entry
    };
    assert!(
        serde_json::to_string(&with_id)
            .expect("json")
            .ends_with(r#""note":"n","lastToolCallId":"id"}"#)
    );
}

#[test]
fn the_feedback_path_follows_the_agent_dir_rule() {
    let home = PathBuf::from("/h");
    assert_eq!(
        path_under(Some(PathBuf::from("/x/agent")), &home),
        PathBuf::from("/x/agent/feedback.jsonl")
    );
    assert_eq!(
        path_under(None, &home),
        PathBuf::from("/h/.config/spidair/agent/feedback.jsonl")
    );
    assert_eq!(
        path_under(Some(PathBuf::new()), &home),
        PathBuf::from("/h/.config/spidair/agent/feedback.jsonl"),
        "an empty agent dir counts as unset"
    );
}

#[test]
fn iso_utc_matches_to_iso_string() {
    assert_eq!(iso_utc(T0), "2023-11-14T22:13:20.000Z");
    assert_eq!(iso_utc(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso_utc(-1), "1969-12-31T23:59:59.999Z");
    // 2000-02-29, a leap day.
    assert_eq!(iso_utc(951_782_400_000), "2000-02-29T00:00:00.000Z");
}

#[test]
fn scrub_hides_credential_shapes_and_secret_field_values() {
    let token = fake_github_token();
    let field = format!("pass{}{}", "word=", "hunter2hunter2");
    let out = scrub(&format!("token {token} and {field}"));
    assert!(!out.contains(&token));
    assert!(!out.contains("hunter2hunter2"));
    assert!(out.contains("[REDACTED:"));
    assert_eq!(scrub("plain words"), "plain words");
}

#[test]
fn every_cost_in_the_list_is_accepted_and_others_are_not() {
    let mut h = Harness::new();
    for cost in COSTS {
        let answer = h.tool(&args("t", cost, "n"));
        assert_eq!(answer["isError"], false, "{cost}");
        h.event(EventName::SessionStart, Value::Null);
    }
    assert_eq!(h.tool(&args("t", "both ", "n"))["isError"], true);
}
