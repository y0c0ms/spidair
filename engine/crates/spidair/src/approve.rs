//! Tool approval in the line mode: the question the user answers on stdin, the `/approve` command, and the mode badge.
//! The approver and the composed hook are in `spidair-approve` and `guard`; this file is the terminal side.
//!
//! The line loop and the question share one stdin reader ([`crate::input::stdin`]): the loop reads only between runs,
//! the question only while a run waits for its answer. Print, json and rpc modes have no question ([`bridge`] gives
//! none): a call that needs one is refused with the reason.
//!
//! Behaviour from oh-my-pi's approval prompt (MIT, packages/coding-agent/src/tools/approval.ts at v18.20.0; the
//! behaviour, not the code). Copyright (c) 2025 Mario Zechner (oh-my-pi contributors).

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use spidair::config::Env;
use spidair::input::stdin;
use spidair_approve::{Answer, Approver, AskBridge, AskRequest, Mode, UnknownMode};
use spidair_types::{BoxFuture, Error, Result};

use crate::args::{Args, Mode as OutputMode};

/// The environment variable a subagent's parent sets to its current mode: the child starts in it unless `--approve`
/// is given (see [`start_mode`]). An engine that took a session over from a rebuilt binary (the `restart_engine` tool)
/// gets its live mode the same way, so a `/approve` of this session carries over.
pub(crate) const INHERITED_MODE_ENV: &str = "SPIDAIR_APPROVAL_MODE";
/// The environment variable an engine that hands a session over sets to the "always this session" grants it holds: a
/// JSON array of `[tool, pattern]` pairs (see [`Approver::grants`]). The new engine is the same session, so the same
/// answers must not be asked again while the operator is away.
pub(crate) const GRANTS_ENV: &str = "SPIDAIR_APPROVAL_GRANTS";

/// The question bridge of this process: the terminal prompt when a person can answer on stdin (not print, json, rpc or
/// interactive mode: the interactive screen has no question yet, so a call that needs one is refused with the reason).
/// It reads the mode when it asks, so a `/approve` between runs changes the offered answers.
pub(crate) fn bridge(args: &Args) -> Option<Arc<dyn AskBridge>> {
    (!args.print_mode() && args.mode != Some(OutputMode::Rpc) && !crate::interactive::wanted(args))
        .then(|| Arc::new(LineBridge) as Arc<dyn AskBridge>)
}

/// Asks on the terminal: the question goes to stdout and the answer is the next line of stdin.
struct LineBridge;

impl AskBridge for LineBridge {
    fn ask(&self, req: AskRequest) -> BoxFuture<'_, Answer> {
        Box::pin(async move {
            let session = req.offers_session;
            let mut out = std::io::stdout();
            let _ = write!(out, "\n{}", question(&req, session));
            let _ = out.flush();
            answer(stdin().next_line().await.as_deref(), session)
        })
    }
}

/// The question: the tool, the grant pattern (what `a` remembers) and what the call does. `session` offers `a`; in
/// `ask` mode only `y` and `n` are offered, since nothing is remembered there.
pub(crate) fn question(req: &AskRequest, session: bool) -> String {
    let offer = if session {
        "[y] once, [a] always this session, [n] deny"
    } else {
        "[y] once, [n] deny"
    };
    format!(
        "Allow {} (tool {}, pattern `{}`)? {offer}: ",
        req.summary, req.tool, req.pattern
    )
}

/// The answer to a question: `y` runs the call once, `a` runs it and the key for the session (only when `session` is
/// offered; otherwise `a` is refused like any other line), anything else (`n`, an empty line, the end of input)
/// refuses it.
pub(crate) fn answer(line: Option<&str>, session: bool) -> Answer {
    match line.map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("y") => Answer::AllowOnce,
        Some(s) if session && s.eq_ignore_ascii_case("a") => Answer::AllowSession,
        _ => Answer::Deny,
    }
}

/// Whether `line` is the `/approve` command, alone or with a mode name.
pub(crate) fn is_command(line: &str) -> bool {
    line == "/approve" || line.starts_with("/approve ")
}

/// The output of `/approve [mode]`: without a mode, the current mode and the valid ones; with one, the mode is switched
/// for this session (grants are kept). A bad name gives the error, which lists the valid modes.
pub(crate) fn command(line: &str, approver: &Approver) -> String {
    let name = line.strip_prefix("/approve").unwrap_or(line).trim();
    if name.is_empty() {
        return status(approver.mode());
    }
    match name.parse::<Mode>() {
        Ok(mode) => {
            approver.set_mode(mode);
            format!("Approval mode set to {} for this session.", badge(mode))
        }
        Err(e) => e.to_string(),
    }
}

/// The current mode with its badge, and the four modes.
fn status(mode: Mode) -> String {
    let modes = Mode::ALL.map(Mode::as_str).join(", ");
    format!(
        "Approval mode: {}. Modes: {modes}. Switch with /approve <mode>.",
        badge(mode)
    )
}

/// The mode's badge, as the startup and `/approve` output show it: `[ask]`, `[cached]`, `[write]` or `[yolo]`.
pub(crate) fn badge(mode: Mode) -> String {
    format!("[{mode}]")
}

/// The mode a name gives; the error names `source` and lists the valid modes.
fn named(name: &str, source: &str) -> Result<Mode> {
    name.parse()
        .map_err(|e: UnknownMode| Error::Config(format!("{source}: {e}")))
}

/// The mode this process starts in, first wins: `--approve`, then the mode its parent has now
/// ([`INHERITED_MODE_ENV`]), then `approval.mode` in the agent dir's `settings.json`, else yolo.
pub(crate) fn start_mode(args: &Args, agent_dir: &Path, env: &Env) -> Result<Mode> {
    if let Some(mode) = args.approve {
        return Ok(mode);
    }
    if let Some(name) = env.get(INHERITED_MODE_ENV) {
        return named(&name, INHERITED_MODE_ENV);
    }
    match settings_mode(agent_dir)? {
        Some(name) => named(&name, "approval.mode in settings.json"),
        None => Ok(Mode::Yolo),
    }
}

/// `approval.mode` of the agent dir's `settings.json`; a missing file or key gives none. A file that is not valid
/// JSON gives `ask`, the strictest mode, until it is fixed: a broken file must not leave the run yolo. The startup
/// notice says so. An `approval` that is not an object (`"approval": "ask"`) is an error: it read as "not set", which is yolo.
fn settings_mode(agent_dir: &Path) -> Result<Option<String>> {
    let text = match std::fs::read_to_string(agent_dir.join("settings.json")) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let Ok(settings) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) else {
        spidair_types::startup_notice(&format!(
            "settings.json could not be read: approvals fall back to {} until it is fixed",
            Mode::Ask
        ));
        return Ok(Some(Mode::Ask.as_str().to_owned()));
    };
    let approval = match settings.get("approval") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(approval)) => approval,
        Some(other) => {
            return Err(Error::Config(format!(
                "approval in settings.json must be an object like {{\"mode\": \"ask\"}} (got {other})"
            )));
        }
    };
    match approval.get("mode") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(name)) => Ok(Some(name.clone())),
        Some(other) => Err(Error::Config(format!(
            "approval.mode in settings.json must be a string: ask, cached, write or yolo (got {other})"
        ))),
    }
}

/// The approval state a process starts with from its environment, after the mode: the grants in [`GRANTS_ENV`], which
/// an engine that handed a session over sets. Nothing when the variable is absent.
pub(crate) fn inherited_grants(env: &Env) -> Result<Vec<(String, String)>> {
    // The variable stays in the environment of an engine that restarted, and its subagents inherit that: the answers
    // were given to the session, not to them.
    let child = crate::subagents::spawn_depth(env) > 0;
    let Some(text) = env.get(GRANTS_ENV).filter(|_| !child) else {
        return Ok(Vec::new());
    };
    serde_json::from_str(&text).map_err(|e| {
        Error::Config(format!(
            "{GRANTS_ENV}: expected a JSON array of [tool, pattern] pairs: {e}"
        ))
    })
}

/// The value of [`GRANTS_ENV`] for `grants`.
pub(crate) fn grants_env_value(grants: &[(String, String)]) -> String {
    serde_json::to_string(grants).unwrap_or_else(|_| "[]".to_owned())
}

/// The approver of this process: its start mode (see [`start_mode`]), for the session in `cwd`, with the grants an
/// engine that handed the session over kept (see [`inherited_grants`]).
pub(crate) fn approver(args: &Args, agent_dir: &Path, env: &Env, cwd: &Path) -> Result<Arc<Approver>> {
    let approver = Approver::new(cwd, start_mode(args, agent_dir, env)?)
        .with_agent_dir(agent_dir, env.home().ok())
        .protecting(crate::guard_settings::protected(env, cwd));
    approver.restore_grants(&inherited_grants(env)?);
    Ok(Arc::new(approver))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn request() -> AskRequest {
        AskRequest {
            tool: "bash".into(),
            pattern: "rm".into(),
            summary: "bash `rm x`".into(),
            detail: "rm x".into(),
            offers_session: true,
            deny_focused: false,
            rule: None,
        }
    }

    #[test]
    fn question_names_the_tool_pattern_and_summary() {
        assert_eq!(
            question(&request(), true),
            "Allow bash `rm x` (tool bash, pattern `rm`)? [y] once, [a] always this session, [n] deny: "
        );
        assert_eq!(
            question(&request(), false),
            "Allow bash `rm x` (tool bash, pattern `rm`)? [y] once, [n] deny: ",
            "ask mode offers no session grant"
        );
    }

    #[test]
    fn y_allows_once_a_allows_for_the_session_everything_else_denies() {
        assert_eq!(answer(Some("y"), true), Answer::AllowOnce);
        assert_eq!(answer(Some(" Y "), true), Answer::AllowOnce);
        assert_eq!(answer(Some("a"), true), Answer::AllowSession);
        assert_eq!(answer(Some("n"), true), Answer::Deny);
        assert_eq!(answer(Some(""), true), Answer::Deny);
        assert_eq!(answer(Some("yes"), true), Answer::Deny);
        assert_eq!(answer(None, true), Answer::Deny, "end of input refuses");
    }

    #[test]
    fn ask_mode_has_no_a_answer() {
        assert_eq!(answer(Some("a"), false), Answer::Deny, "ask mode: a is refused");
        assert_eq!(answer(Some("y"), false), Answer::AllowOnce);
    }

    #[test]
    fn approve_command_without_a_mode_shows_the_current_mode_and_the_four() {
        let approver = Approver::new("/w", Mode::Write);
        assert_eq!(
            command("/approve", &approver),
            "Approval mode: [write]. Modes: ask, cached, write, yolo. Switch with /approve <mode>."
        );
        assert!(is_command("/approve"));
        assert!(is_command("/approve write"));
        assert!(!is_command("/approved"));
        assert!(!is_command("/quit"));
    }

    #[test]
    fn approve_command_switches_for_the_session_and_refuses_a_bad_mode() {
        let approver = Approver::new("/w", Mode::Yolo);
        assert_eq!(
            command("/approve ask", &approver),
            "Approval mode set to [ask] for this session."
        );
        assert_eq!(approver.mode(), Mode::Ask);
        let bad = command("/approve always", &approver);
        assert_eq!(
            bad, "unknown approval mode `always`: use ask, cached, write or yolo",
            "the error names the valid modes"
        );
        assert_eq!(approver.mode(), Mode::Ask, "a bad name changes nothing");
    }

    #[test]
    fn badge_is_the_mode_in_brackets() {
        for mode in Mode::ALL {
            assert_eq!(badge(mode), format!("[{}]", mode.as_str()));
        }
        assert_eq!(badge(Mode::Cached), "[cached]");
    }

    #[test]
    fn bridge_asks_only_where_a_person_can_answer() {
        let line = Args::try_parse_from(["spidair", "fix"]).unwrap();
        assert!(bridge(&line).is_some());
        for argv in [
            vec!["spidair", "-p", "fix"],
            vec!["spidair", "--mode", "json", "fix"],
            vec!["spidair", "--mode", "rpc"],
        ] {
            let args = Args::try_parse_from(argv.clone()).unwrap();
            assert!(bridge(&args).is_none(), "{argv:?}");
        }
    }

    fn argv(words: &[&str]) -> Args {
        Args::try_parse_from(std::iter::once("spidair").chain(words.iter().copied())).unwrap()
    }

    fn settings_file(dir: &Path, text: &str) {
        std::fs::write(dir.join("settings.json"), text).unwrap();
    }

    #[test]
    fn start_mode_is_flag_then_inherited_then_settings_then_yolo() {
        let dir = tempfile::tempdir().unwrap();
        let none = Env::fixed(Vec::<(&str, &str)>::new());
        let inherited = Env::fixed([(INHERITED_MODE_ENV, "write")]);
        assert_eq!(
            start_mode(&argv(&[]), dir.path(), &none).unwrap(),
            Mode::Yolo,
            "the default"
        );
        settings_file(dir.path(), r#"{"approval": {"mode": "cached"}}"#);
        assert_eq!(
            start_mode(&argv(&[]), dir.path(), &none).unwrap(),
            Mode::Cached,
            "settings"
        );
        assert_eq!(
            start_mode(&argv(&[]), dir.path(), &inherited).unwrap(),
            Mode::Write,
            "the parent's mode beats settings"
        );
        assert_eq!(
            start_mode(&argv(&["--approve", "ask"]), dir.path(), &inherited).unwrap(),
            Mode::Ask,
            "the flag beats both"
        );
    }

    #[test]
    fn settings_without_the_key_or_file_give_yolo() {
        let dir = tempfile::tempdir().unwrap();
        let none = Env::fixed(Vec::<(&str, &str)>::new());
        settings_file(dir.path(), r#"{"approval": {}, "defaultModel": "x"}"#);
        assert_eq!(start_mode(&argv(&[]), dir.path(), &none).unwrap(), Mode::Yolo);
        settings_file(dir.path(), "\u{feff}{\"approval\": {\"mode\": \"write\"}}");
        assert_eq!(
            start_mode(&argv(&[]), dir.path(), &none).unwrap(),
            Mode::Write,
            "a BOM is skipped"
        );
    }

    #[test]
    fn a_broken_settings_file_falls_back_to_ask_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let none = Env::fixed(Vec::<(&str, &str)>::new());
        settings_file(dir.path(), r#"{"approval": {"mode": "yolo""#);
        assert_eq!(
            start_mode(&argv(&[]), dir.path(), &none).unwrap(),
            Mode::Ask,
            "not yolo, and not the default"
        );
        let notices = spidair_types::take_startup_notices();
        assert!(
            notices
                .contains(&"settings.json could not be read: approvals fall back to ask until it is fixed".to_owned()),
            "{notices:?}"
        );
        assert_eq!(
            start_mode(&argv(&["--approve", "yolo"]), dir.path(), &none).unwrap(),
            Mode::Yolo,
            "a flag still wins over a broken file"
        );
    }

    /// A folder in place of the file: it is there and cannot be read, which is not the same as no settings.
    #[test]
    fn a_settings_file_that_cannot_be_read_stops_the_start_instead_of_giving_yolo() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("settings.json")).unwrap();
        let none = Env::fixed(Vec::<(&str, &str)>::new());
        assert!(start_mode(&argv(&[]), dir.path(), &none).is_err());
        assert_eq!(
            start_mode(&argv(&["--approve", "ask"]), dir.path(), &none).unwrap(),
            Mode::Ask,
            "a flag needs no settings"
        );
    }

    /// The engine that takes a session over runs what the user allowed for the session, and still asks for the rest.
    #[tokio::test]
    async fn a_restarted_engine_keeps_the_grants_it_is_handed_and_no_others() {
        let dir = tempfile::tempdir().unwrap();
        let start = |vars: Vec<(&str, &str)>| approver(&argv(&[]), dir.path(), &Env::fixed(vars), Path::new("/w"));
        let handed = r#"[["bash","rm"],["edit","src"]]"#;
        let restarted = start(vec![(INHERITED_MODE_ENV, "cached"), (GRANTS_ENV, handed)]).unwrap();
        assert_eq!(
            restarted.grants(),
            [
                ("bash".to_owned(), "rm".to_owned()),
                ("edit".to_owned(), "src".to_owned())
            ]
        );
        let rm = serde_json::json!({"command": "rm x"});
        let mv = serde_json::json!({"command": "mv x y"});
        assert_eq!(
            restarted.check("bash", &rm, None).await,
            Ok(()),
            "allowed before the restart"
        );
        assert!(restarted.check("bash", &mv, None).await.is_err(), "never allowed");

        let fresh = start(vec![(INHERITED_MODE_ENV, "cached")]).unwrap();
        assert!(fresh.grants().is_empty(), "nothing handed over, nothing granted");
        assert!(fresh.check("bash", &rm, None).await.is_err());

        let err = start(vec![(GRANTS_ENV, "rm")]).err().unwrap().to_string();
        assert!(
            err.contains("SPIDAIR_APPROVAL_GRANTS: expected a JSON array of [tool, pattern] pairs"),
            "{err}"
        );
    }

    #[test]
    fn bad_modes_are_errors_that_list_the_valid_ones() {
        let dir = tempfile::tempdir().unwrap();
        let none = Env::fixed(Vec::<(&str, &str)>::new());
        let inherited = Env::fixed([(INHERITED_MODE_ENV, "always")]);
        let err = start_mode(&argv(&[]), dir.path(), &inherited).unwrap_err().to_string();
        assert!(err.contains(INHERITED_MODE_ENV), "{err}");
        assert!(err.contains("use ask, cached, write or yolo"), "{err}");
        settings_file(dir.path(), r#"{"approval": {"mode": "always-ask"}}"#);
        let err = start_mode(&argv(&[]), dir.path(), &none).unwrap_err().to_string();
        assert!(
            err.contains("approval.mode in settings.json: unknown approval mode `always-ask`"),
            "{err}"
        );
        assert!(err.contains("use ask, cached, write or yolo"), "{err}");
        for wrong in [r#""ask""#, r#"["ask"]"#, "true"] {
            settings_file(dir.path(), &format!(r#"{{"approval": {wrong}}}"#));
            let err = start_mode(&argv(&[]), dir.path(), &none).unwrap_err().to_string();
            assert!(
                err.contains("must be an object") && err.contains(wrong),
                "{wrong}: {err}"
            );
            let flag = start_mode(&argv(&["--approve", "write"]), dir.path(), &none).unwrap();
            assert_eq!(flag, Mode::Write, "a flag still wins");
        }
        for unset in [
            "{}",
            r#"{"approval": null}"#,
            r#"{"approval": {}}"#,
            r#"{"approval": {"mode": null}}"#,
        ] {
            settings_file(dir.path(), unset);
            assert_eq!(
                start_mode(&argv(&[]), dir.path(), &none).unwrap(),
                Mode::Yolo,
                "{unset}"
            );
        }
        settings_file(dir.path(), r#"{"approval": {"mode": 3}}"#);
        let err = start_mode(&argv(&[]), dir.path(), &none).unwrap_err().to_string();
        assert!(
            err.contains("must be a string") && err.contains("ask, cached, write or yolo"),
            "{err}"
        );
        assert!(Args::try_parse_from(["spidair", "--approve", "always"]).is_err());
    }

    /// The variable of a restart stays in that engine's environment: a subagent of it inherits the variable and must
    /// not take over the operator's answers.
    #[test]
    fn a_subagent_does_not_inherit_the_session_grants() {
        let grants = r#"[["bash","cargo"]]"#;
        let env = Env::fixed([(GRANTS_ENV, grants)]);
        assert_eq!(inherited_grants(&env).unwrap(), [("bash".into(), "cargo".into())]);
        let env = Env::fixed([(GRANTS_ENV, grants), ("SPIDAIR_SUBAGENT_DEPTH", "0")]);
        assert_eq!(
            inherited_grants(&env).unwrap().len(),
            1,
            "depth 0 is the session itself"
        );
        let env = Env::fixed([(GRANTS_ENV, grants), ("SPIDAIR_SUBAGENT_DEPTH", "1")]);
        assert_eq!(inherited_grants(&env).unwrap().len(), 0, "a child starts without them");
    }
}
