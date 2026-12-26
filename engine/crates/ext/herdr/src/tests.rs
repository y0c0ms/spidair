//! Unit tests of the herdr port. The TypeScript tests ran a sh stub as the herdr binary; here the herdr commands are
//! checked as `Effect::RunProcess` values, and the pane file is checked on disk in a temp dir. Each test names the
//! rule in `index.ts` or `reporter.ts` it covers.

use std::collections::HashMap;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use spidair_ext::effect::Effect;
use spidair_ext::event::{EventName, HostEvent};
use spidair_ext::registry::{Cx, Extension};
use spidair_ext::ui_state::UiState;

use crate::agents::{AgentRow, format_agents, parse_agents, percent_of};
use crate::platform::{Process, is_spidair_image, remove_pane_file, write_pane_file};
use crate::reporter::{
    AgentState, Metadata, PaneRecord, clean, herdr_env, metadata_args, pane_dir_for, pane_file_name, record_json,
    release_args, resume_argv, session_args, state_args,
};
use crate::{HostInfo, PortedExt, wall_clock_ms};

const BIN: &str = "/opt/herdr/bin/herdr";
const PANE: &str = "w5:p1M";

fn map_of(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

/// The variables herdr sets inside a pane.
fn inside_herdr() -> Vec<(&'static str, &'static str)> {
    vec![("HERDR_ENV", "1"), ("HERDR_BIN_PATH", BIN), ("HERDR_PANE_ID", PANE)]
}

/// A test rig: the extension, its UI state, the effects it pushed and a clock the test moves by hand.
struct Rig {
    ext: PortedExt,
    ui: UiState,
    effects: Vec<Effect>,
    now: Arc<AtomicU64>,
    /// The scratch directory the pane files go to (`XDG_STATE_HOME`).
    dir: tempfile::TempDir,
}

impl Rig {
    fn new(vars: &[(&str, &str)], pid: u32) -> Self {
        let env = map_of(vars);
        let now = Arc::new(AtomicU64::new(1000));
        let clock_now = Arc::clone(&now);
        let ext = PortedExt::new(
            move |key| env.get(key).cloned(),
            pid,
            Box::new(move || clock_now.load(Ordering::SeqCst)),
        );
        Self {
            ext,
            ui: UiState::default(),
            effects: Vec::new(),
            now,
            dir: tempfile::tempdir().expect("tempdir"),
        }
    }

    /// Inside herdr with a scratch `XDG_STATE_HOME`, pid 4242.
    fn inside() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().to_string_lossy().to_string();
        let mut vars = inside_herdr();
        vars.push(("XDG_STATE_HOME", state.as_str()));
        let mut rig = Self::new(&vars, 4242);
        rig.dir = dir;
        rig
    }

    fn set_time(&self, ms: u64) {
        self.now.store(ms, Ordering::SeqCst);
    }

    fn fire(&mut self, name: EventName, payload: Value) -> Value {
        let mut cx = Cx {
            ui: &mut self.ui,
            effects: &mut self.effects,
        };
        self.ext.on_event(&HostEvent::new(name, payload), &mut cx)
    }

    fn bus(&mut self, channel: &str, data: &Value) {
        let mut cx = Cx {
            ui: &mut self.ui,
            effects: &mut self.effects,
        };
        self.ext.on_bus(channel, data, &mut cx);
    }

    fn tick(&mut self) {
        let mut cx = Cx {
            ui: &mut self.ui,
            effects: &mut self.effects,
        };
        self.ext.tick(&mut cx);
    }

    fn quiet(&mut self, quiet: bool) {
        let mut cx = Cx {
            ui: &mut self.ui,
            effects: &mut self.effects,
        };
        self.ext.set_quiet(quiet, &mut cx);
    }

    /// The argv of every herdr command queued since the last call. Every effect must be a `RunProcess`.
    fn sent(&mut self) -> Vec<Vec<String>> {
        self.effects
            .drain(..)
            .map(|effect| match effect {
                Effect::RunProcess {
                    program,
                    args,
                    env: _,
                    timeout_ms,
                } => {
                    assert_eq!(program, BIN);
                    assert_eq!(timeout_ms, 2000);
                    args
                }
                other => panic!("unexpected effect {other:?}"),
            })
            .collect()
    }

    fn session(&mut self, id: &str) {
        self.ext.set_host(HostInfo {
            session_id: Some(id.to_string()),
            model: Some("anthropic/claude".to_string()),
            ..HostInfo::default()
        });
    }
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_string()).collect()
}

/// Argv of `report-agent` for the state, seq and resume command given.
fn report(state: &str, seq: &str, extra: &[&str]) -> Vec<String> {
    let mut args = argv(&[
        "pane",
        "report-agent",
        PANE,
        "--source",
        "spidair",
        "--agent",
        "spidair",
        "--state",
        state,
        "--seq",
        seq,
    ]);
    args.extend(extra.iter().map(|e| (*e).to_string()));
    args
}

/// Index of the first argv that is a `report-agent` for `state`.
fn state_of(args: &[String]) -> Option<&str> {
    let at = args.iter().position(|a| a == "--state")?;
    args.get(at + 1).map(String::as_str)
}

fn resume_tail(model: Option<&str>) -> Vec<&'static str> {
    match model {
        Some(_) => vec!["--", "spidair", "--session", "sess-1", "--model", "anthropic/claude"],
        None => vec!["--", "spidair", "--session", "sess-1"],
    }
}

// ---- environment and paths ------------------------------------------------------------------------------------

/// The environment of every queued herdr command (`RunProcess::env`), in push order.
fn sent_envs(rig: &mut Rig) -> Vec<std::collections::BTreeMap<String, String>> {
    rig.effects
        .iter()
        .map(|effect| match effect {
            Effect::RunProcess { env, .. } => env.clone(),
            other => panic!("unexpected effect {other:?}"),
        })
        .collect()
}

#[test]
fn a_command_for_a_pane_in_a_named_session_carries_its_socket_and_session() {
    // herdr injects HERDR_SOCKET_PATH into the pane; a named session also names HERDR_SESSION. Every command passes
    // both, so it reaches the pane's own session and not the default one (the pane is not on the default socket).
    let mut vars = inside_herdr();
    vars.push(("HERDR_SOCKET_PATH", r"\\.\pipe\herdr-work"));
    vars.push(("HERDR_SESSION", "work"));
    let mut rig = Rig::new(&vars, 4242);
    rig.session("s1");
    rig.fire(EventName::SessionStart, json!({}));
    let envs = sent_envs(&mut rig);
    assert!(!envs.is_empty(), "session start reports to herdr");
    for env in envs {
        assert_eq!(
            env.get("HERDR_SOCKET_PATH").map(String::as_str),
            Some(r"\\.\pipe\herdr-work")
        );
        assert_eq!(env.get("HERDR_SESSION").map(String::as_str), Some("work"));
    }
}

#[test]
fn a_command_outside_a_named_session_carries_only_the_socket_it_was_given() {
    let mut vars = inside_herdr();
    vars.push(("HERDR_SOCKET_PATH", "/run/herdr.sock"));
    let mut rig = Rig::new(&vars, 4242);
    rig.session("s1");
    rig.fire(EventName::SessionStart, json!({}));
    let envs = sent_envs(&mut rig);
    assert!(!envs.is_empty(), "session start reports to herdr");
    for env in envs {
        assert_eq!(env.len(), 1, "{env:?}");
        assert_eq!(
            env.get("HERDR_SOCKET_PATH").map(String::as_str),
            Some("/run/herdr.sock")
        );
    }
}

#[test]
fn herdr_env_needs_the_flag_the_binary_and_the_pane() {
    // reporter.ts herdrEnv: HERDR_ENV must be "1", and both HERDR_BIN_PATH and HERDR_PANE_ID must be set.
    let full = map_of(&inside_herdr());
    assert!(herdr_env(&|k| full.get(k).cloned()).is_some());
    for missing in ["HERDR_ENV", "HERDR_BIN_PATH", "HERDR_PANE_ID"] {
        let mut vars = full.clone();
        vars.remove(missing);
        assert!(herdr_env(&|k| vars.get(k).cloned()).is_none(), "without {missing}");
    }
    let flag_zero = map_of(&[("HERDR_ENV", "0"), ("HERDR_BIN_PATH", BIN), ("HERDR_PANE_ID", PANE)]);
    assert!(herdr_env(&|k| flag_zero.get(k).cloned()).is_none());
    let empty_pane = map_of(&[("HERDR_ENV", "1"), ("HERDR_BIN_PATH", BIN), ("HERDR_PANE_ID", "")]);
    assert!(herdr_env(&|k| empty_pane.get(k).cloned()).is_none());
}

#[test]
fn pane_dir_prefers_xdg_state_then_home_then_nothing() {
    // reporter.ts paneDirFor
    let xdg = map_of(&[("XDG_STATE_HOME", "/xs"), ("HOME", "/h")]);
    assert_eq!(
        pane_dir_for(&|k| xdg.get(k).cloned()),
        Some("/xs/spidair/herdr-panes".into())
    );
    let home = map_of(&[("HOME", "/h")]);
    assert_eq!(
        pane_dir_for(&|k| home.get(k).cloned()),
        Some("/h/.local/state/spidair/herdr-panes".into())
    );
    let none = map_of(&[("XDG_STATE_HOME", "")]);
    assert_eq!(pane_dir_for(&|k| none.get(k).cloned()), None);
}

#[test]
fn pane_file_name_maps_each_unit_outside_the_safe_set_to_an_underscore() {
    // reporter.ts paneFileName: herdr ids look like "w5:p1M"; JS replaces per UTF-16 unit.
    assert_eq!(pane_file_name("w5:p1M"), "w5_p1M.json");
    assert_eq!(pane_file_name("a.b-c_d"), "a.b-c_d.json");
    assert_eq!(pane_file_name("é😀"), "___.json");
}

// ---- text and argv builders -------------------------------------------------------------------------------------

#[test]
fn clean_flattens_controls_and_whitespace_then_truncates_by_utf16_units() {
    // reporter.ts clean
    assert_eq!(clean("  a\tb\n\n c\u{1}d  ", 60), "a b c d");
    assert_eq!(clean("abcdefghijk", 10), "abcdefghi…");
    assert_eq!(clean("abcdefghij", 10), "abcdefghij");
    // one emoji is two units: budget 3 keeps one emoji and the ellipsis
    assert_eq!(clean("😀😀😀", 4), "😀…");
    assert_eq!(clean("abc", 0), "…");
}

#[test]
fn resume_argv_is_refused_for_apostrophes_and_control_characters() {
    // reporter.ts resumeArgv
    assert_eq!(
        resume_argv("sess-1", Some("anthropic/claude")),
        Some(argv(&["spidair", "--session", "sess-1", "--model", "anthropic/claude"]))
    );
    assert_eq!(
        resume_argv("sess-1", Some("")),
        Some(argv(&["spidair", "--session", "sess-1"]))
    );
    assert_eq!(resume_argv("it's", None), None);
    assert_eq!(resume_argv("sess\n1", None), None);
    assert_eq!(resume_argv("sess-1", Some("m\u{7f}")), None);
}

#[test]
fn session_args_name_the_session_and_its_file_with_the_resume_after_dashes() {
    // reporter.ts has no session report; this is herdr's `pane report-agent-session` (add-herdr-support.mdx)
    let resume = argv(&["spidair", "--session", "s"]);
    assert_eq!(
        session_args(PANE, 3, "s", Some("/p/s.jsonl"), Some(&resume)),
        argv(&[
            "pane",
            "report-agent-session",
            PANE,
            "--source",
            "spidair",
            "--agent",
            "spidair",
            "--seq",
            "3",
            "--agent-session-id",
            "s",
            "--agent-session-path",
            "/p/s.jsonl",
            "--",
            "spidair",
            "--session",
            "s",
        ])
    );
    assert_eq!(
        session_args(PANE, 3, "s", None, None),
        argv(&[
            "pane",
            "report-agent-session",
            PANE,
            "--source",
            "spidair",
            "--agent",
            "spidair",
            "--seq",
            "3",
            "--agent-session-id",
            "s"
        ])
    );
}

#[test]
fn state_args_carry_message_and_resume_only_when_given() {
    // reporter.ts stateArgs
    let resume = argv(&["spidair", "--session", "s"]);
    assert_eq!(
        state_args(PANE, AgentState::Blocked, 7, Some("waiting: ok?"), Some(&resume)),
        argv(&[
            "pane",
            "report-agent",
            PANE,
            "--source",
            "spidair",
            "--agent",
            "spidair",
            "--state",
            "blocked",
            "--seq",
            "7",
            "--message",
            "waiting: ok?",
            "--",
            "spidair",
            "--session",
            "s",
        ])
    );
    assert_eq!(
        state_args(PANE, AgentState::Idle, 8, Some(""), None),
        report("idle", "8", &[])
    );
    assert_eq!(
        state_args(PANE, AgentState::Working, 9, None, None),
        report("working", "9", &[])
    );
}

#[test]
fn release_args_name_the_pane_and_the_seq() {
    // reporter.ts releaseArgs
    assert_eq!(
        release_args(PANE, 12),
        argv(&[
            "pane",
            "release-agent",
            PANE,
            "--source",
            "spidair",
            "--agent",
            "spidair",
            "--seq",
            "12"
        ])
    );
}

#[test]
fn metadata_args_add_title_and_tokens_only_when_present() {
    // reporter.ts metadataArgs: title (cleaned, 60), display name (cleaned, 80), tokens, ttl 600000, seq
    let full = metadata_args(&Metadata {
        pane: PANE,
        seq: 5,
        title: Some("fix\nthe build"),
        display_agent: "spidair: m",
        ctx_pct: Some(40.0),
        cache_pct: Some(3.0),
    });
    assert_eq!(
        full,
        argv(&[
            "pane",
            "report-metadata",
            PANE,
            "--source",
            "user:spidair",
            "--agent",
            "spidair",
            "--title",
            "fix the build",
            "--display-agent",
            "spidair: m",
            "--token",
            "ctx=40%",
            "--token",
            "cache=3%",
            "--ttl-ms",
            "600000",
            "--seq",
            "5",
        ])
    );
    let bare = metadata_args(&Metadata {
        pane: PANE,
        seq: 6,
        title: Some(""),
        display_agent: "spidair: no model",
        ctx_pct: None,
        cache_pct: None,
    });
    assert_eq!(
        bare,
        argv(&[
            "pane",
            "report-metadata",
            PANE,
            "--source",
            "user:spidair",
            "--agent",
            "spidair",
            "--display-agent",
            "spidair: no model",
            "--ttl-ms",
            "600000",
            "--seq",
            "6",
        ])
    );
}

#[test]
fn pane_record_has_the_bridge_fields_and_a_newline() {
    // reporter.ts writePaneFile body: { pane, pid, sessionId, sessionFile? } as JSON plus "\n"
    let with_file = PaneRecord {
        pane: PANE,
        pid: 9,
        session_id: "s1",
        session_file: Some("/x/s1.jsonl"),
    };
    assert_eq!(
        record_json(&with_file),
        "{\"pane\":\"w5:p1M\",\"pid\":9,\"sessionId\":\"s1\",\"sessionFile\":\"/x/s1.jsonl\"}\n"
    );
    let without = PaneRecord {
        session_file: None,
        ..with_file
    };
    assert_eq!(
        record_json(&without),
        "{\"pane\":\"w5:p1M\",\"pid\":9,\"sessionId\":\"s1\"}\n"
    );
}

// ---- agents and percentages -------------------------------------------------------------------------------------

#[test]
fn percent_of_takes_a_number_or_the_first_non_null_of_pct_percent_value() {
    // index.ts percentOf: rounded, clamped to 0..100, numbers only
    assert_eq!(percent_of(&json!(42.6)), Some(43.0));
    assert_eq!(percent_of(&json!(150)), Some(100.0));
    assert_eq!(percent_of(&json!(-5)), Some(0.0));
    assert_eq!(percent_of(&json!({ "pct": 12 })), Some(12.0));
    assert_eq!(percent_of(&json!({ "pct": null, "percent": 7 })), Some(7.0));
    assert_eq!(percent_of(&json!({ "value": 8.5 })), Some(9.0));
    assert_eq!(percent_of(&json!({ "pct": "12" })), None);
    assert_eq!(percent_of(&json!({})), None);
    assert_eq!(percent_of(&json!("12")), None);
    assert_eq!(percent_of(&json!([12])), None);
}

#[test]
fn parse_agents_tries_the_known_shapes() {
    // index.ts parseAgents: a bare array, result.agents, agents, result.agent_list
    let rows = |out: &str| {
        parse_agents(out)
            .into_iter()
            .map(|r| (r.name, r.state, r.pane))
            .collect::<Vec<_>>()
    };
    let want = vec![("pi".to_string(), "idle".to_string(), "w1:p1".to_string())];
    let item = r#"{"name":"pi","agent_status":"idle","pane_id":"w1:p1"}"#;
    assert_eq!(rows(&format!("[{item}]")), want);
    assert_eq!(rows(&format!("{{\"result\":{{\"agents\":[{item}]}}}}")), want);
    assert_eq!(rows(&format!("{{\"agents\":[{item}]}}")), want);
    assert_eq!(rows(&format!("{{\"result\":{{\"agent_list\":[{item}]}}}}")), want);
    // result.agents is null: the next key wins
    assert_eq!(
        rows(&format!("{{\"result\":{{\"agents\":null}},\"agents\":[{item}]}}")),
        want
    );
    // a non-array list, bad JSON, a scalar: no rows
    assert_eq!(parse_agents("{\"agents\":\"x\"}"), Vec::<AgentRow>::new());
    assert_eq!(parse_agents("not json"), Vec::<AgentRow>::new());
    assert_eq!(parse_agents("42"), Vec::<AgentRow>::new());
    assert_eq!(parse_agents("{\"result\":[]}"), Vec::<AgentRow>::new());
}

#[test]
fn parse_agents_reads_string_or_number_keys_and_dashes_the_rest() {
    // index.ts pick: first string or number among the keys; "-" when none
    let out = r#"[{"agent":"x","status":"busy","pane":7},"skipped",["list","not","object"],{"state":2.5}]"#;
    assert_eq!(
        parse_agents(out),
        vec![
            AgentRow {
                name: "x".into(),
                state: "busy".into(),
                pane: "7".into(),
            },
            AgentRow {
                name: "-".into(),
                state: "-".into(),
                pane: "-".into(),
            },
            AgentRow {
                name: "-".into(),
                state: "2.5".into(),
                pane: "-".into(),
            },
        ]
    );
}

#[test]
fn format_agents_aligns_columns_and_reports_an_empty_list() {
    // index.ts formatAgents
    assert_eq!(format_agents(&[]), "no herdr agents");
    let rows = vec![
        AgentRow {
            name: "pi".into(),
            state: "idle".into(),
            pane: "w1:p1".into(),
        },
        AgentRow {
            name: "spidair-long".into(),
            state: "-".into(),
            pane: "w2:p2".into(),
        },
    ];
    assert_eq!(
        format_agents(&rows),
        "NAME          STATE  PANE\npi            idle   w1:p1\nspidair-long  -      w2:p2"
    );
}

#[test]
fn clock_reads_wall_time_and_the_default_constructor_is_a_no_op_outside_herdr() {
    // index.ts Date.now default; default env is the process env: nothing is subscribed unless that is a herdr pane.
    assert!(wall_clock_ms() > 1_600_000_000_000);
    let ext = PortedExt::default();
    assert_eq!(ext.name(), "herdr");
    let set = |key| std::env::var(key).is_ok_and(|v| !v.is_empty());
    let in_pane = std::env::var("HERDR_ENV").is_ok_and(|v| v == "1") && set("HERDR_BIN_PATH") && set("HERDR_PANE_ID");
    assert_eq!(EventName::ALL.into_iter().any(|name| ext.handles(name)), in_pane);
}

// ---- outside herdr ----------------------------------------------------------------------------------------------

#[test]
fn outside_herdr_nothing_is_subscribed_and_nothing_is_sent() {
    // index.ts: `if (!env) return;` before any pi.on
    let mut rig = Rig::new(&[("HERDR_ENV", "1")], 1);
    for name in EventName::ALL {
        assert!(!rig.ext.handles(name), "{}", name.as_str());
    }
    assert!(rig.fire(EventName::SessionStart, Value::Null).is_null());
    rig.bus("spidair:ctx", &json!(10));
    rig.set_time(99_000);
    rig.tick();
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new());
}

#[test]
fn subscribed_events_are_the_ones_the_port_reads_and_the_session_switch() {
    // index.ts pi.on names: session_start, session_shutdown, agent_start, agent_settled, ui_prompt_start,
    // ui_prompt_end, input, model_select; session_switch is the host's event for an in-process session change;
    // tool_execution_start and tool_execution_end re-send the state within a run (tool_boundary); the message events
    // carry the spoken line (spoken.rs)
    let rig = Rig::inside();
    let subscribed: Vec<&str> = EventName::ALL
        .into_iter()
        .filter(|n| rig.ext.handles(*n))
        .map(EventName::as_str)
        .collect();
    assert_eq!(
        subscribed,
        vec![
            "session_start",
            "session_shutdown",
            "session_switch",
            "input",
            "agent_start",
            "agent_settled",
            "message_start",
            "message_update",
            "message_end",
            "tool_execution_start",
            "tool_execution_end",
            "model_select",
            "ui_prompt_start",
            "ui_prompt_end",
        ]
    );
    assert_eq!(rig.ext.name(), "herdr");
}

// ---- session, state and metadata ----------------------------------------------------------------------------------

#[test]
fn session_start_reports_idle_with_the_resume_command_then_the_metadata_and_writes_the_pane_file() {
    // index.ts session_start: reportState(true), sendMeta(true), then writePaneFile when dir and session are set
    let mut rig = Rig::inside();
    rig.ext.set_host(HostInfo {
        session_id: Some("sess-1".into()),
        session_file: Some("/s/sess-1.jsonl".into()),
        model: Some("anthropic/claude".into()),
        session_name: Some("refactor".into()),
    });
    rig.fire(EventName::SessionStart, Value::Null);
    let sent = rig.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(
        sent[0],
        argv(&[
            "pane",
            "report-agent-session",
            PANE,
            "--source",
            "spidair",
            "--agent",
            "spidair",
            "--seq",
            "1000",
            "--agent-session-id",
            "sess-1",
            "--agent-session-path",
            "/s/sess-1.jsonl",
            "--",
            "spidair",
            "--session",
            "sess-1",
            "--model",
            "anthropic/claude",
        ])
    );
    assert_eq!(sent[1], report("idle", "1001", &resume_tail(Some("m"))));
    assert_eq!(
        sent[2],
        argv(&[
            "pane",
            "report-metadata",
            PANE,
            "--source",
            "user:spidair",
            "--agent",
            "spidair",
            "--title",
            "refactor",
            "--display-agent",
            "spidair: anthropic/claude",
            "--ttl-ms",
            "600000",
            "--seq",
            "1002",
        ])
    );
    let file = rig.dir.path().join("spidair").join("herdr-panes").join("w5_p1M.json");
    let text = fs::read_to_string(&file).expect("pane file");
    assert_eq!(
        text,
        "{\"pane\":\"w5:p1M\",\"pid\":4242,\"sessionId\":\"sess-1\",\"sessionFile\":\"/s/sess-1.jsonl\"}\n"
    );
    assert!(!rig.dir.path().join("spidair/herdr-panes/w5_p1M.json.4242.tmp").exists());
}

#[test]
fn session_start_without_a_session_id_sends_no_resume_and_writes_no_pane_file() {
    // index.ts session_start: writePaneFile only with paneDir && sessionId; reportState has no resume without it
    let mut rig = Rig::inside();
    rig.fire(EventName::SessionStart, Value::Null);
    let sent = rig.sent();
    assert_eq!(sent[0], report("idle", "1000", &[]));
    assert!(!rig.dir.path().join("spidair").exists());
}

#[test]
fn a_session_switch_reports_the_new_session_file_and_resume_then_the_state_and_rewrites_the_pane_file() {
    // The host runs session_switch after /new, /fork, /clone, /resume and /tree: the session is reported again
    let mut rig = Rig::inside();
    rig.ext.set_host(HostInfo {
        session_id: Some("sess-1".into()),
        session_file: Some("/s/sess-1.jsonl".into()),
        model: Some("anthropic/claude".into()),
        session_name: None,
    });
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    // The file names this process, which runs: it is its own record, not another spidair's.
    processes(&mut rig, &[(4242, Some("spidair"))]);
    rig.ext.set_host(HostInfo {
        session_id: Some("sess-2".into()),
        session_file: Some("/s/sess-2.jsonl".into()),
        model: Some("anthropic/claude".into()),
        session_name: None,
    });
    rig.fire(EventName::SessionSwitch, Value::Null);
    let sent = rig.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0][1], "report-agent-session");
    assert!(sent[0].windows(2).any(|w| w == ["--agent-session-id", "sess-2"]));
    assert!(
        sent[0]
            .windows(2)
            .any(|w| w == ["--agent-session-path", "/s/sess-2.jsonl"])
    );
    assert!(sent[0].ends_with(&argv(&["spidair", "--session", "sess-2", "--model", "anthropic/claude"])[..]));
    assert_eq!(sent[1][1], "report-agent");
    assert!(sent[1].ends_with(&argv(&["spidair", "--session", "sess-2", "--model", "anthropic/claude"])[..]));
    let file = rig.dir.path().join("spidair").join("herdr-panes").join("w5_p1M.json");
    let text = fs::read_to_string(&file).expect("pane file");
    assert_eq!(
        text,
        "{\"pane\":\"w5:p1M\",\"pid\":4242,\"sessionId\":\"sess-2\",\"sessionFile\":\"/s/sess-2.jsonl\"}\n"
    );
}

#[test]
fn a_switch_to_the_same_session_sends_nothing() {
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    rig.fire(EventName::SessionSwitch, Value::Null);
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new());
}

#[test]
fn a_switch_without_a_session_file_removes_the_previous_pane_file() {
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    let file = rig.dir.path().join("spidair").join("herdr-panes").join("w5_p1M.json");
    assert!(file.exists());
    rig.ext.set_host(HostInfo::default());
    rig.fire(EventName::SessionSwitch, Value::Null);
    assert!(!file.exists());
    assert_eq!(rig.sent().len(), 1, "the state is reported without a resume command");
}

#[test]
fn the_host_hands_the_session_to_the_extension_before_the_event() {
    // Extension::set_session: the host's session view; a null file is reported without a path
    let mut rig = Rig::inside();
    Extension::set_session(&mut rig.ext, &json!({"id": "sess-9", "file": null}));
    rig.fire(EventName::SessionStart, Value::Null);
    let sent = rig.sent();
    assert_eq!(sent[0][1], "report-agent-session");
    assert!(sent[0].windows(2).any(|w| w == ["--agent-session-id", "sess-9"]));
    assert!(!sent[0].contains(&"--agent-session-path".to_string()));
}

#[test]
fn a_tool_boundary_during_a_run_resends_the_state_even_when_unchanged() {
    // herdr can drop the authority of an unidentified reporter mid-run; the next tool boundary sends it again
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.set_time(1500);
    rig.fire(EventName::AgentStart, Value::Null);
    rig.sent();
    rig.set_time(1600);
    rig.fire(EventName::ToolExecutionStart, json!({ "toolName": "bash" }));
    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "the state again; the metadata is inside its window");
    assert_eq!(state_of(&sent[0]), Some("working"));
    rig.set_time(1700);
    rig.fire(EventName::ToolExecutionEnd, json!({ "toolName": "bash" }));
    assert_eq!(state_of(&rig.sent()[0]), Some("working"));
}

#[test]
fn a_tool_boundary_outside_a_run_sends_no_state() {
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    rig.set_time(1500);
    rig.fire(EventName::ToolExecutionEnd, json!({ "toolName": "bash" }));
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new());
}

#[test]
fn a_session_with_a_model_reports_it_at_start_instead_of_no_model() {
    // the host gives the model with the session facts (set_session); without it the display reads "no model"
    let mut rig = Rig::inside();
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    Extension::set_session(
        &mut rig.ext,
        &json!({ "id": "sess-1", "file": null, "model": "anthropic/claude" }),
    );
    rig.fire(EventName::SessionStart, Value::Null);
    let sent = rig.sent();
    assert!(
        sent.iter()
            .any(|args| args.contains(&"spidair: anthropic/claude".to_string()))
    );
    assert!(!sent.iter().any(|args| args.contains(&"spidair: no model".to_string())));
}

#[test]
fn a_model_change_resends_the_state_with_the_new_resume_command() {
    // index.ts reportState: the key holds state, message, session and model; model_select changes it
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    rig.set_time(20_000);
    rig.fire(
        EventName::ModelSelect,
        json!({ "model": { "provider": "openai", "id": "gpt" } }),
    );
    let sent = rig.sent();
    assert_eq!(sent.len(), 2, "state and metadata");
    assert_eq!(
        sent[0],
        report(
            "idle",
            "20000",
            &["--", "spidair", "--session", "sess-1", "--model", "openai/gpt"]
        )
    );
    assert!(sent[1].contains(&"spidair: openai/gpt".to_string()));
}

#[test]
fn model_select_without_a_model_clears_it_and_a_missing_part_reads_undefined() {
    // index.ts model_select: `event.model ? provider/id : undefined`; template prints undefined for a missing part
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    rig.set_time(30_000);
    rig.fire(EventName::ModelSelect, json!({ "model": null }));
    let sent = rig.sent();
    assert_eq!(
        sent[0],
        report("idle", "30000", &["--", "spidair", "--session", "sess-1"])
    );
    assert!(sent[1].contains(&"spidair: no model".to_string()));
    rig.set_time(40_000);
    rig.fire(EventName::ModelSelect, json!({ "model": { "provider": "p" } }));
    let sent = rig.sent();
    assert!(sent.iter().any(|a| a.contains(&"spidair: p/undefined".to_string())));
}

#[test]
fn run_state_follows_agent_start_and_settled_and_unchanged_states_are_not_resent() {
    // index.ts agent_start / agent_settled: reportState on change only; agent_settled also sendMeta
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    rig.set_time(1500);
    rig.fire(EventName::AgentStart, Value::Null);
    let sent = rig.sent();
    assert_eq!(state_of(&sent[0]), Some("working"));
    rig.set_time(1600);
    rig.fire(EventName::AgentStart, Value::Null);
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new(), "same state, nothing new");
    rig.set_time(1700);
    rig.fire(EventName::AgentSettled, Value::Null);
    let sent = rig.sent();
    assert_eq!(state_of(&sent[0]), Some("idle"));
    // the metadata report of agent_settled is inside the 5 s window: no send yet, one trailing report armed
    assert_eq!(sent.len(), 1);
}

/// The states of the `report-agent` calls sent since the last look.
fn states(rig: &mut Rig) -> Vec<String> {
    rig.sent()
        .iter()
        .filter(|args| args.get(1).is_some_and(|a| a == "report-agent"))
        .filter_map(|args| state_of(args).map(str::to_owned))
        .collect()
}

#[test]
fn with_a_host_that_watches_for_quiet_a_settled_run_stays_working_until_nothing_is_pending() {
    // The operator is notified on herdr's working -> idle, so a run that left a job behind must not report idle.
    let mut rig = Rig::inside();
    rig.session("sess-1");
    assert!(rig.ext.defer_idle(false));
    rig.fire(EventName::SessionStart, Value::Null);
    assert_eq!(states(&mut rig), ["idle"], "a fresh start waits for the operator");
    rig.fire(EventName::AgentStart, Value::Null);
    assert_eq!(states(&mut rig), ["working"]);
    rig.fire(EventName::AgentSettled, Value::Null);
    assert_eq!(
        states(&mut rig),
        Vec::<String>::new(),
        "a settled run alone is not idle"
    );
    rig.quiet(false);
    assert_eq!(
        states(&mut rig),
        Vec::<String>::new(),
        "a job runs: still working, said once"
    );
    rig.quiet(true);
    assert_eq!(states(&mut rig), ["idle"]);
    rig.quiet(true);
    assert_eq!(
        states(&mut rig),
        Vec::<String>::new(),
        "the same verdict again sends nothing"
    );
    rig.fire(EventName::AgentStart, Value::Null);
    rig.fire(EventName::AgentSettled, Value::Null);
    assert_eq!(
        states(&mut rig),
        ["working"],
        "the last quiet does not count for a new run"
    );
}

#[test]
fn a_restarted_engine_claims_no_state_before_the_first_verdict() {
    // The old engine left the pane `working`; an `idle` before the continuation run would notify.
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.ext.defer_idle(true);
    rig.fire(EventName::SessionStart, Value::Null);
    let start = rig.sent();
    assert!(
        start.iter().all(|a| a[1] == "report-metadata"),
        "no state, and herdr takes no session report before one: {start:?}"
    );
    rig.quiet(false);
    let first = rig.sent();
    assert_eq!(
        first.iter().map(|a| a[1].as_str()).collect::<Vec<_>>(),
        ["report-agent", "report-agent-session"]
    );
    assert_eq!(state_of(&first[0]), Some("working"));
    rig.fire(EventName::UiPromptStart, json!({"title": "Allow?"}));
    assert_eq!(states(&mut rig), ["blocked"]);
    rig.quiet(false);
    assert_eq!(states(&mut rig), Vec::<String>::new());
    rig.fire(EventName::UiPromptEnd, Value::Null);
    assert_eq!(states(&mut rig), ["working"]);
}

#[test]
fn outside_herdr_no_quiet_watch_is_asked_for() {
    let mut ext = PortedExt::new(|_| None, 1, Box::new(|| 0));
    assert!(!ext.defer_idle(false));
}

#[test]
fn a_blocking_prompt_reports_blocked_with_its_title_and_nested_prompts_do_not_repeat() {
    // index.ts ui_prompt_start / ui_prompt_end: outermost prompt only; title cleared when the count reaches zero
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    rig.set_time(1100);
    rig.fire(EventName::UiPromptStart, json!({ "title": "Allow\trm -rf?\n" }));
    let sent = rig.sent();
    assert_eq!(state_of(&sent[0]), Some("blocked"));
    assert!(sent[0].contains(&"waiting: Allow rm -rf?".to_string()));
    // a nested start does not count again, but it still sets the title (index.ts), so the report text changes
    rig.fire(EventName::UiPromptStart, json!({ "title": "second" }));
    let sent = rig.sent();
    assert!(sent[0].contains(&"waiting: second".to_string()));
    rig.fire(EventName::UiPromptEnd, Value::Null);
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new(), "still one prompt open");
    rig.fire(EventName::UiPromptEnd, Value::Null);
    let sent = rig.sent();
    assert_eq!(state_of(&sent[0]), Some("idle"));
    assert!(!sent[0].iter().any(|a| a == "--message"));
    // a prompt with no title says "decision"; an end without a start does not go negative
    rig.fire(EventName::UiPromptStart, json!({}));
    let sent = rig.sent();
    assert!(sent[0].contains(&"waiting: decision".to_string()));
    rig.fire(EventName::UiPromptEnd, Value::Null);
    rig.fire(EventName::UiPromptEnd, Value::Null);
    assert_eq!(state_of(&rig.sent()[0]), Some("idle"));
}

#[test]
fn a_blank_prompt_title_is_kept_as_empty_text() {
    // index.ts: `event.title ? clean(event.title, 60) : undefined`: a whitespace title is truthy, cleans to ""
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    // the message is "waiting: " + "" and then cleaned like any message, which trims it to "waiting:"
    rig.fire(EventName::UiPromptStart, json!({ "title": "   " }));
    let sent = rig.sent();
    assert!(sent[0].contains(&"waiting:".to_string()));
}

#[test]
fn a_seq_is_strictly_increasing_even_when_the_clock_stands_still() {
    // index.ts makeSeq: max(now, last + 1)
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.fire(EventName::AgentStart, Value::Null);
    let seqs: Vec<String> = rig
        .sent()
        .iter()
        .map(|a| a[a.iter().position(|x| x == "--seq").expect("seq") + 1].clone())
        .collect();
    assert_eq!(seqs, vec!["1000", "1001", "1002", "1003"]);
}

#[test]
fn metadata_is_throttled_and_a_trailing_report_fires_at_the_window_end() {
    // index.ts sendMeta: one report per 5000 ms; the trailing report is the timer, here tick()
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    rig.set_time(2000);
    rig.bus("spidair:ctx", &json!({ "pct": 40 }));
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new(), "inside the window");
    rig.set_time(5999);
    rig.tick();
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new(), "window not over");
    rig.set_time(6000);
    rig.tick();
    let sent = rig.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains(&"ctx=40%".to_string()));
    rig.tick();
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new(), "the trailing report fires once");
}

#[test]
fn bus_percentages_go_into_the_metadata_tokens() {
    // index.ts pi.events.on("spidair:ctx"/"spidair:cache-stats"): percentOf, then sendMeta
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    rig.set_time(10_000);
    rig.bus("spidair:cache-stats", &json!(0.5));
    let sent = rig.sent();
    assert!(sent[0].contains(&"cache=1%".to_string()));
    rig.set_time(20_000);
    rig.bus("spidair:ctx", &json!("nope"));
    rig.bus("spidair:other", &json!(10));
    assert_eq!(
        rig.sent(),
        Vec::<Vec<String>>::new(),
        "invalid and unknown channels send nothing"
    );
}

#[test]
fn the_first_prompt_becomes_the_title_when_there_is_no_session_name() {
    // index.ts input: first non-blank text, cleaned to 60 units; the title falls back to it in sendMeta
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    rig.set_time(10_000);
    assert!(rig.fire(EventName::Input, json!({ "text": "   " })).is_null());
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new());
    rig.fire(EventName::Input, json!({ "text": "  fix\nthe build  " }));
    let sent = rig.sent();
    assert!(sent[0].contains(&"fix the build".to_string()));
    rig.set_time(20_000);
    rig.fire(EventName::Input, json!({ "text": "second prompt" }));
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new(), "only the first prompt counts");
}

#[test]
fn a_session_name_beats_the_first_prompt_and_an_empty_name_does_not() {
    // index.ts sendMeta: `pi.getSessionName() || firstPrompt`
    let mut rig = Rig::inside();
    rig.ext.set_host(HostInfo {
        session_id: Some("sess-1".into()),
        session_name: Some(String::new()),
        ..HostInfo::default()
    });
    rig.fire(EventName::Input, json!({ "text": "from prompt" }));
    rig.set_time(9000);
    rig.fire(EventName::SessionStart, Value::Null);
    let sent = rig.sent();
    assert!(sent.iter().any(|a| a.contains(&"from prompt".to_string())));
    // A real name wins over the prompt that came before it.
    let mut named = Rig::inside();
    named.ext.set_host(HostInfo {
        session_id: Some("sess-1".into()),
        session_name: Some("my name".into()),
        ..HostInfo::default()
    });
    named.fire(EventName::Input, json!({ "text": "from prompt" }));
    named.set_time(9000);
    named.fire(EventName::SessionStart, Value::Null);
    let sent = named.sent();
    assert!(sent.iter().any(|a| a.contains(&"my name".to_string())), "{sent:?}");
    assert!(!sent.iter().any(|a| a.contains(&"from prompt".to_string())), "{sent:?}");
}

#[test]
fn a_non_string_input_text_is_ignored() {
    // index.ts input: typeof event.text === "string"
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    rig.set_time(10_000);
    rig.fire(EventName::Input, json!({ "text": 5 }));
    rig.fire(EventName::Input, Value::Null);
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new());
}

#[test]
fn a_session_without_id_still_reports_states_but_never_a_resume_command() {
    // index.ts reportState: `sessionId ? resumeArgv(...) : undefined`, and the empty id is no id
    let mut rig = Rig::inside();
    rig.ext.set_host(HostInfo {
        session_id: Some(String::new()),
        ..HostInfo::default()
    });
    rig.fire(EventName::SessionStart, Value::Null);
    assert_eq!(rig.sent()[0], report("idle", "1000", &[]));
    rig.set_time(5000);
    rig.fire(EventName::AgentStart, Value::Null);
    assert_eq!(state_of(&rig.sent()[0]), Some("working"));
}

#[test]
fn a_session_id_with_an_apostrophe_drops_the_resume_command() {
    // reporter.ts resumeArgv returns undefined: the state is still reported, without "--"
    let mut rig = Rig::inside();
    rig.ext.set_host(HostInfo {
        session_id: Some("it's".into()),
        ..HostInfo::default()
    });
    rig.fire(EventName::SessionStart, Value::Null);
    let sent = rig.sent();
    assert_eq!(sent[0][1], "report-agent-session");
    assert!(!sent[0].contains(&"--".to_string()));
    assert_eq!(sent[1], report("idle", "1001", &[]));
    assert!(!sent[1].contains(&"--".to_string()));
}

// ---- shutdown -------------------------------------------------------------------------------------------------

#[test]
fn a_quit_removes_the_pane_file_and_sends_the_release_once() {
    // index.ts session_shutdown: release and pane file removal on "quit" only; a second shutdown is ignored
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    let pane_file = rig.dir.path().join("spidair/herdr-panes/w5_p1M.json");
    assert!(pane_file.exists());
    rig.set_time(3000);
    rig.fire(EventName::SessionShutdown, json!({ "reason": "quit" }));
    let sent = rig.sent();
    assert_eq!(sent, vec![release_args(PANE, 3000)], "release with the next seq");
    assert!(!pane_file.exists());
    rig.fire(EventName::SessionShutdown, json!({ "reason": "quit" }));
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new());
}

#[test]
fn other_shutdown_reasons_keep_the_pane_and_send_nothing() {
    // index.ts session_shutdown: "Other reasons start a new session that reports itself."
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    rig.fire(EventName::SessionShutdown, json!({ "reason": "reload" }));
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new());
    assert!(rig.dir.path().join("spidair/herdr-panes/w5_p1M.json").exists());
}

#[test]
fn a_quit_leaves_a_pane_file_of_another_process_alone() {
    // A child or a parent in the same pane writes its own pid into the record: only the writer's quit removes it.
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    let pane_file = rig.dir.path().join("spidair/herdr-panes/w5_p1M.json");
    let other = PaneRecord {
        pane: PANE,
        pid: 7,
        session_id: "sess-parent",
        session_file: None,
    };
    fs::write(&pane_file, record_json(&other)).expect("write");
    rig.fire(EventName::SessionShutdown, json!({ "reason": "quit" }));
    assert_eq!(fs::read_to_string(&pane_file).expect("read"), record_json(&other));
}

#[test]
fn a_quit_without_a_pane_directory_still_releases() {
    // index.ts: `if (paneDir) removePaneFile(...)` is separate from the release
    let vars: Vec<(&str, &str)> = inside_herdr();
    let mut rig = Rig::new(&vars, 1);
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    rig.fire(EventName::SessionShutdown, json!({ "reason": "quit" }));
    assert_eq!(rig.sent().len(), 1);
}

#[test]
fn after_a_shutdown_nothing_is_sent_until_the_next_session_start() {
    // index.ts: `stopped` silences reportState and sendMeta; session_start clears it
    let mut rig = Rig::inside();
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.sent();
    rig.fire(EventName::SessionShutdown, json!({ "reason": "reload" }));
    rig.fire(EventName::AgentStart, Value::Null);
    rig.bus("spidair:ctx", &json!(10));
    rig.set_time(60_000);
    rig.tick();
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new());
    rig.fire(EventName::SessionStart, Value::Null);
    assert_ne!(rig.sent(), Vec::<Vec<String>>::new());
}

#[test]
fn a_shutdown_outside_herdr_is_a_no_op() {
    // index.ts: no handler is registered outside herdr
    let mut rig = Rig::new(&[], 1);
    assert!(
        rig.fire(EventName::SessionShutdown, json!({ "reason": "quit" }))
            .is_null()
    );
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new());
}

#[test]
fn without_a_home_or_state_dir_the_session_is_reported_and_no_pane_file_is_written() {
    // index.ts session_start: `if (paneDir && sessionId)`; no HOME and no XDG_STATE_HOME means no paneDir
    let mut rig = Rig::new(&inside_herdr(), 1);
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    assert_eq!(rig.sent().len(), 3);
}

// ---- command runner ----------------------------------------------------------------------------------------------

#[test]
fn a_ui_prompt_outside_herdr_is_ignored_and_the_default_command_is_none() {
    // index.ts: no handlers outside herdr; Extension::command has the default body
    let mut rig = Rig::new(&[], 1);
    assert!(rig.fire(EventName::UiPromptStart, json!({ "title": "x" })).is_null());
    assert_eq!(rig.sent(), Vec::<Vec<String>>::new());
    let mut ext = PortedExt::default();
    let mut cx = Cx {
        ui: &mut rig.ui,
        effects: &mut rig.effects,
    };
    assert_eq!(ext.command("anything", "", &mut cx), None);
}

#[test]
fn the_pane_file_helpers_write_atomically_and_tolerate_errors() {
    // reporter.ts writePaneFile / removePaneFile: best effort, errors ignored
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("panes");
    write_pane_file(&target, "a.json", 7, "one\n");
    write_pane_file(&target, "a.json", 7, "two\n");
    assert_eq!(fs::read_to_string(target.join("a.json")).expect("read"), "two\n");
    assert!(!target.join("a.json.7.tmp").exists());
    remove_pane_file(&target, "a.json");
    remove_pane_file(&target, "a.json");
    assert!(!target.join("a.json").exists());
    // a directory that cannot be created: nothing happens, nothing panics
    let blocker = dir.path().join("file");
    fs::write(&blocker, "x").expect("write");
    write_pane_file(&blocker.join("sub"), "a.json", 7, "x");
    remove_pane_file(&blocker.join("sub"), "a.json");
}

#[test]
fn record_struct_serializes_through_the_same_path_the_host_reads() {
    // reporter.ts PaneRecord: round trip through serde_json
    let record = PaneRecord {
        pane: PANE,
        pid: 3,
        session_id: "s",
        session_file: None,
    };
    let text = record_json(&record);
    let back: Value = serde_json::from_str(&text).expect("json");
    assert_eq!(back, json!({ "pane": PANE, "pid": 3, "sessionId": "s" }));
}

#[test]
fn release_argv_has_the_source_and_agent_fields_herdr_expects() {
    // reporter.ts releaseArgs: fixed source and agent names
    let args = release_args("p", 1);
    assert_eq!(args[1], "release-agent");
    assert!(args.windows(2).any(|w| w == ["--source", "spidair"]));
    assert!(args.windows(2).any(|w| w == ["--agent", "spidair"]));
}

// ---- a pane file of another process ----------------------------------------------------------------------------

/// A pid that no process has (far above the kernel's pid limit).
const DEAD_PID: u32 = 2_000_000_000;
/// Pid 1 runs on every unix machine: a live process that is not spidair, as a reused pid would be.
const REUSED_PID: u32 = 1;
/// A pid that stands for a spidair of another session in the same pane.
const LIVE_SPIDAIR_PID: u32 = 7;

fn write_foreign_pane_file(rig: &Rig, pid: u32) -> (std::path::PathBuf, String) {
    let pane_dir = rig.dir.path().join("spidair/herdr-panes");
    fs::create_dir_all(&pane_dir).expect("pane dir");
    let text = format!("{{\"pane\":\"{PANE}\",\"pid\":{pid},\"sessionId\":\"other\"}}\n");
    let path = pane_dir.join("w5_p1M.json");
    fs::write(&path, &text).expect("write");
    (path, text)
}

/// Replaces the owner check's process lookup, so the test does not depend on the operating system: the pids in `table`
/// run, with the image name given (`None`: the image is not shown), and every other pid is gone.
fn processes(rig: &mut Rig, table: &[(u32, Option<&str>)]) {
    let table: Vec<(u32, Option<String>)> = table
        .iter()
        .map(|(pid, image)| (*pid, image.map(str::to_owned)))
        .collect();
    rig.ext.process = Box::new(move |pid| match table.iter().find(|(p, _)| *p == pid) {
        Some((_, image)) => Process::Running { image: image.clone() },
        None => Process::Gone,
    });
}

/// A session start with a foreign pane file in place: the notices and log lines it queued, and the herdr commands.
fn start_with_foreign_file(rig: &mut Rig) -> (Vec<Effect>, Vec<Effect>) {
    rig.session("sess-1");
    rig.fire(EventName::SessionStart, Value::Null);
    rig.effects
        .drain(..)
        .partition(|effect| matches!(effect, Effect::Notify { .. } | Effect::Log { .. }))
}

#[test]
fn a_live_spidair_pane_file_is_kept_and_logged_but_not_shown() {
    // The operator's live pane file is not replaced by a spidair that merely runs in the same pane: the file is kept,
    // the herdr commands still go out, and one log line names the live pid. Nothing is shown on the screen.
    let mut rig = Rig::inside();
    processes(&mut rig, &[(LIVE_SPIDAIR_PID, Some("spidair"))]);
    let (path, text) = write_foreign_pane_file(&rig, LIVE_SPIDAIR_PID);
    let (notices, commands) = start_with_foreign_file(&mut rig);
    assert_eq!(fs::read_to_string(&path).expect("read"), text);
    assert!(
        !notices.iter().any(|effect| matches!(effect, Effect::Notify { .. })),
        "{notices:?}"
    );
    let [Effect::Log { message }] = notices.as_slice() else {
        panic!("one log line: {notices:?}");
    };
    assert!(message.contains(&format!("live pid {LIVE_SPIDAIR_PID}")), "{message}");
    assert!(!commands.is_empty(), "the herdr state report still goes out");
}

#[test]
fn a_dead_pids_pane_file_is_replaced_without_any_notice() {
    // A record of a process that has exited is stale: this pid writes its own record in its place.
    let mut rig = Rig::inside();
    processes(&mut rig, &[]);
    let (path, _) = write_foreign_pane_file(&rig, DEAD_PID);
    let (notices, _) = start_with_foreign_file(&mut rig);
    let record: Value = serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("json");
    assert_eq!(record["pid"], json!(4242));
    assert!(notices.is_empty(), "no notice or log line: {notices:?}");
}

#[test]
fn a_live_pid_that_is_not_spidair_is_replaced_without_any_notice() {
    // A pid reused by another program: its image is not spidair, so the record is stale.
    let mut rig = Rig::inside();
    processes(&mut rig, &[(REUSED_PID, Some("systemd"))]);
    let (path, _) = write_foreign_pane_file(&rig, REUSED_PID);
    let (notices, _) = start_with_foreign_file(&mut rig);
    let record: Value = serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("json");
    assert_eq!(record["pid"], json!(4242));
    assert!(notices.is_empty(), "no notice or log line: {notices:?}");
}

#[test]
fn a_live_pid_whose_image_cannot_be_read_is_replaced_without_any_notice() {
    // Another user's process: its executable is not shown, so it is not known to be spidair.
    let mut rig = Rig::inside();
    processes(&mut rig, &[(LIVE_SPIDAIR_PID, None)]);
    let (path, _) = write_foreign_pane_file(&rig, LIVE_SPIDAIR_PID);
    let (notices, _) = start_with_foreign_file(&mut rig);
    let record: Value = serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("json");
    assert_eq!(record["pid"], json!(4242));
    assert!(notices.is_empty(), "no notice or log line: {notices:?}");
}

#[test]
fn only_the_spidair_image_names_are_spidair() {
    assert!(is_spidair_image("spidair"));
    assert!(is_spidair_image("spidair.exe"));
    assert!(is_spidair_image("SPIDAIR.EXE"));
    assert!(!is_spidair_image("spidair-old"));
    assert!(!is_spidair_image("bash"));
    assert!(!is_spidair_image("herdr"));
}

#[cfg(target_os = "linux")]
#[test]
fn the_linux_lookup_reads_the_pid_state_and_the_executable() {
    // This test binary runs, and is not spidair; a pid no process has is gone.
    let me = std::process::id();
    match crate::platform::process(me) {
        Process::Running { image: Some(image) } => assert!(!is_spidair_image(&image), "{image}"),
        other => panic!("this test process runs with a named image: {other:?}"),
    }
    assert_eq!(crate::platform::process(DEAD_PID), Process::Gone);
}

/// The answer to a spoken message, as the agent loop tells it.
impl Rig {
    fn says(&mut self, text: &str) {
        self.fire(
            EventName::MessageStart,
            json!({"message": {"role": "user", "content": [{"type": "text", "text": text}], "timestamp": 1_766_750_000_123_u64}}),
        );
    }

    fn begins_answer(&mut self) {
        self.fire(
            EventName::MessageStart,
            json!({"message": {"role": "assistant", "content": []}}),
        );
        self.fire(
            EventName::MessageUpdate,
            json!({"assistantMessageEvent": {"type": "text_start", "contentIndex": 0}}),
        );
    }

    fn writes(&mut self, delta: &str) {
        self.fire(
            EventName::MessageUpdate,
            json!({"assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": delta}}),
        );
    }

    fn ends_answer(&mut self, stop: &str) {
        self.fire(
            EventName::MessageEnd,
            json!({"message": {"role": "assistant", "content": [], "stopReason": stop}}),
        );
    }

    fn spoken_file(&self) -> std::path::PathBuf {
        self.dir.path().join("spidair").join("herdr-spoken").join("w5_p1M.json")
    }

    fn spoken_record(&self) -> Option<Value> {
        let text = fs::read_to_string(self.spoken_file()).ok()?;
        Some(serde_json::from_str(&text).expect("a whole record"))
    }

    /// Each line of the file: its text, and `+` when it is complete.
    fn spoken_lines(&self) -> Vec<String> {
        let record = self.spoken_record().expect("a file of spoken lines");
        let line = |l: &Value| {
            let mark = if l["complete"] == true { "+" } else { "" };
            format!("{}{mark}", l["text"].as_str().expect("text"))
        };
        record["lines"].as_array().expect("lines").iter().map(line).collect()
    }

    /// In a session, with a spoken message sent.
    fn spoken_to() -> Self {
        let mut rig = Self::inside();
        rig.session("s-1");
        rig.fire(EventName::SessionStart, json!({}));
        rig.says("[voice] How are the pods?");
        rig
    }
}

#[test]
fn a_spoken_line_is_in_the_file_while_the_answer_is_still_written() {
    let mut rig = Rig::spoken_to();
    let record = rig.spoken_record().expect("written when the message is sent");
    assert_eq!(record["lines"], json!([]));
    assert_eq!(record["sessionId"], "s-1");
    assert_eq!(record["pane"], PANE);
    assert_eq!(record["turn"], json!({"at": 1_766_750_000_123_u64, "n": 1}));

    rig.begins_answer();
    for (at, delta) in [
        (2000, "SPO"),
        (2100, "KEN: All"),
        (2200, " run. Two"),
        (2210, " are"),
        (2220, " slow."),
    ] {
        rig.set_time(at);
        rig.writes(delta);
    }
    assert_eq!(
        rig.spoken_lines(),
        ["All run. Two"],
        "a growing line waits 80 ms between two writes"
    );
    rig.set_time(2280);
    rig.writes("\n--");
    assert_eq!(
        rig.spoken_lines(),
        ["All run. Two are slow."],
        "the start of a rule is not said"
    );
    rig.set_time(2281);
    rig.writes("-\n| Pod |");
    assert_eq!(
        rig.spoken_lines(),
        ["All run. Two are slow.+"],
        "a finished line does not wait"
    );
    let written = fs::metadata(rig.spoken_file())
        .and_then(|m| m.modified())
        .expect("mtime");
    rig.set_time(9000);
    rig.writes(" more |\nSPOKEN: not a second time");
    rig.tick();
    rig.ends_answer("stop");
    assert_eq!(rig.spoken_lines(), ["All run. Two are slow.+"]);
    let after = fs::metadata(rig.spoken_file())
        .and_then(|m| m.modified())
        .expect("mtime");
    assert_eq!(written, after, "the written answer costs no writes");
}

#[test]
fn a_rule_is_a_line_of_three_marks_and_only_when_it_is_whole() {
    let mut rig = Rig::spoken_to();
    rig.begins_answer();
    rig.set_time(2000);
    rig.writes("SPOKEN: One.\n---");
    assert_eq!(rig.spoken_lines(), ["One."], "it may still go on: --- like this");
    rig.set_time(3000);
    rig.writes(" two.\n--\nThree.");
    assert_eq!(rig.spoken_lines(), ["One. --- two. -- Three."]);
}

#[test]
fn a_line_that_runs_on_and_on_ends_by_itself() {
    for (length, end) in [(4_000, ""), (4_001, "+")] {
        let mut rig = Rig::spoken_to();
        rig.begins_answer();
        rig.set_time(2000);
        rig.writes(&format!("SPOKEN:{}", "a".repeat(length)));
        assert_eq!(rig.spoken_lines(), [format!("{}{end}", "a".repeat(length))]);
    }
}

#[test]
fn a_second_text_block_begins_on_a_line_of_its_own() {
    let mut rig = Rig::spoken_to();
    rig.begins_answer();
    rig.writes("I looked.");
    rig.fire(
        EventName::MessageUpdate,
        json!({"assistantMessageEvent": {"type": "text_start", "contentIndex": 2}}),
    );
    rig.writes("SPOKEN: All fine.\n---\n");
    assert_eq!(rig.spoken_lines(), ["All fine.+"]);
}

#[test]
fn a_message_whose_text_is_not_in_blocks_is_read_too() {
    let mut rig = Rig::inside();
    rig.session("s-1");
    rig.fire(EventName::SessionStart, json!({}));
    rig.fire(
        EventName::MessageStart,
        json!({"message": {"role": "user", "content": "[voice] so?", "timestamp": 5}}),
    );
    assert_eq!(rig.spoken_record().expect("a voice turn")["turn"]["at"], 5);
}

#[test]
fn a_held_back_piece_is_written_by_the_tick() {
    let mut rig = Rig::spoken_to();
    rig.begins_answer();
    rig.set_time(2000);
    rig.writes("SPOKEN: One");
    rig.set_time(2010);
    rig.writes(" moment.");
    assert_eq!(rig.spoken_lines(), ["One"]);
    rig.set_time(3000);
    rig.tick();
    assert_eq!(rig.spoken_lines(), ["One moment."]);
}

#[test]
fn what_ends_a_spoken_line() {
    for (answer, lines) in [
        ("SPOKEN: It works.\n\nThe rest.", "It works.+"),
        ("SPOKEN: It\nworks.\n***\nThe rest.", "It works.+"),
        ("SPOKEN: It works. --- The rest.", "It works.+"),
        ("SPOKEN:\nIt works.\n---\n", "It works.+"),
        ("**SPOKEN:** It works.\n---\n", "It works.+"),
        ("I looked.\n\nSPOKEN: It works.\n---\n", "It works.+"),
        ("SPOKEN: It works - mostly.\n---\n", "It works - mostly.+"),
    ] {
        for size in [1, 7, answer.len()] {
            let mut rig = Rig::spoken_to();
            rig.begins_answer();
            for piece in answer.as_bytes().chunks(size) {
                rig.writes(std::str::from_utf8(piece).expect("ascii"));
            }
            assert_eq!(rig.spoken_lines(), [lines], "{answer:?} in pieces of {size}");
        }
    }
}

#[test]
fn an_answer_that_is_only_its_spoken_line_is_complete_at_its_end() {
    let mut rig = Rig::spoken_to();
    rig.begins_answer();
    rig.writes("SPOKEN: Done.");
    assert_eq!(
        rig.spoken_lines(),
        [] as [&str; 0],
        "held back: the turn was written a moment ago"
    );
    rig.ends_answer("stop");
    assert_eq!(rig.spoken_lines(), ["Done.+"]);
}

#[test]
fn an_answer_that_came_in_one_piece_is_read_at_its_end() {
    let mut rig = Rig::spoken_to();
    rig.fire(
        EventName::MessageStart,
        json!({"message": {"role": "assistant", "content": []}}),
    );
    let content =
        json!([{"type": "thinking", "thinking": "SPOKEN: no"}, {"type": "text", "text": "SPOKEN: Yes.\n---\nMore."}]);
    rig.fire(
        EventName::MessageEnd,
        json!({"message": {"role": "assistant", "content": content, "stopReason": "stop"}}),
    );
    assert_eq!(rig.spoken_lines(), ["Yes.+"]);
}

#[test]
fn every_answer_of_a_turn_keeps_its_line_and_nothing_else_becomes_one() {
    let mut rig = Rig::spoken_to();
    rig.begins_answer();
    rig.writes("SPOKEN: I look.\n---\n");
    rig.ends_answer("toolUse");
    rig.fire(
        EventName::MessageStart,
        json!({"message": {"role": "toolResult", "content": [{"type": "text", "text": "SPOKEN: output\n---\n"}]}}),
    );
    rig.begins_answer();
    for event in ["thinking_delta", "toolcall_delta"] {
        rig.fire(
            EventName::MessageUpdate,
            json!({"assistantMessageEvent": {"type": event, "contentIndex": 0, "delta": "SPOKEN: thought\n---\n"}}),
        );
    }
    rig.writes("The note says `SPOKEN:` and this:\n```\nSPOKEN: example\n```\nThat is all.");
    rig.ends_answer("toolUse");
    rig.begins_answer();
    rig.writes("SPOKEN: All fine.\n---\n");
    rig.ends_answer("stop");
    assert_eq!(rig.spoken_lines(), ["I look.+", "All fine.+"]);
}

#[test]
fn a_word_of_the_loop_guard_does_not_end_the_answer() {
    let mut rig = Rig::spoken_to();
    rig.begins_answer();
    rig.writes("SPOKEN: I look.\n---\n");
    rig.ends_answer("toolUse");
    rig.says("Loop guard: the same result 3 times in a row.");
    rig.begins_answer();
    rig.writes("SPOKEN: All fine.\n---\n");
    assert_eq!(rig.spoken_lines(), ["I look.+", "All fine.+"]);
}

#[test]
fn a_cut_off_answer_says_so() {
    let mut rig = Rig::spoken_to();
    rig.begins_answer();
    rig.set_time(2000);
    rig.writes("SPOKEN: The first is");
    rig.ends_answer("aborted");
    let record = rig.spoken_record().expect("record");
    assert_eq!(
        record["lines"],
        json!([{"text": "The first is", "complete": false, "aborted": true}])
    );
}

#[test]
fn a_typed_message_another_session_and_the_end_remove_the_file() {
    let ends: [fn(&mut Rig); 3] = [
        |rig| {
            rig.fire(EventName::Input, json!({"text": "How are the pods?"}));
            rig.says("How are the pods?");
        },
        |rig| {
            rig.session("s-2");
            rig.fire(EventName::SessionSwitch, json!({}));
        },
        |rig| {
            rig.fire(EventName::SessionShutdown, json!({"reason": "quit"}));
        },
    ];
    for end in ends {
        let mut rig = Rig::spoken_to();
        rig.begins_answer();
        rig.writes("SPOKEN: One");
        end(&mut rig);
        assert_eq!(rig.spoken_record(), None);
        rig.set_time(9000);
        rig.writes(" more.\n---\n");
        rig.tick();
        rig.ends_answer("stop");
        assert_eq!(rig.spoken_record(), None, "nothing of the old answer comes back");
    }
}

#[test]
fn the_next_spoken_message_begins_with_no_lines() {
    let mut rig = Rig::spoken_to();
    rig.begins_answer();
    rig.writes("SPOKEN: One.\n---\n");
    rig.ends_answer("stop");
    rig.says("[Voice mode. Answer briefly.]\n\n[voice] And now?");
    let record = rig.spoken_record().expect("record");
    assert_eq!(record["turn"]["n"], 2);
    assert_eq!(record["lines"], json!([]));
}

#[cfg(unix)]
#[test]
fn only_the_user_reads_the_spoken_lines() {
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::spoken_to();
    let mode = |path: &std::path::Path| fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode(&rig.spoken_file()), 0o600);
    assert_eq!(mode(rig.spoken_file().parent().expect("dir")), 0o700);
}
