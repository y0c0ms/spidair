//! `spidair choices`: the choices of a picker command as JSON, for a client that shows them instead of the picker (the
//! phone's native picker, through the bridge). `--list` names the picker commands. The choices of `/model`, `/thinking`,
//! `/swarm` and `/leads` come from the same settings and session the interactive run starts with; the other picker
//! commands have no native choices and say why (see `spidair_tui::commands::choices`).

use std::path::Path;
use std::process::ExitCode;

use serde_json::{Value, json};
use spidair::config::{AgentDir, Config, Env};
use spidair_session::Session;
use spidair_tui::commands::CommandData;
use spidair_tui::commands::choices::{Access, Choices, PICKERS, choices};
use spidair_types::{Model, ThinkingLevel};

use crate::args::ChoicesArgs;
use crate::external_host;
use crate::interactive::model_info::model_info;
use crate::interactive::scope;
use crate::setup::register_llama_swap;

/// Runs `spidair choices`: prints the JSON and returns the exit code (1 on a failure, 2 on a usage error).
pub(crate) fn run(args: &ChoicesArgs) -> ExitCode {
    run_in(args, &Env::process())
}

/// [`run`] with the environment the config and the session's dirs are read from.
fn run_in(args: &ChoicesArgs, env: &Env) -> ExitCode {
    if args.list {
        println!("{}", list_json());
        return ExitCode::SUCCESS;
    }
    let Some(command) = args.command.as_deref() else {
        eprintln!("spidair choices: name a command, or pass --list");
        return ExitCode::from(2);
    };
    let name = command.trim_start_matches('/');
    let Some(picker) = PICKERS.iter().find(|p| p.name == name) else {
        eprintln!("spidair choices: /{name} needs no choice when sent bare (see spidair choices --list)");
        return ExitCode::from(2);
    };
    // A command without native choices needs no model, so it does not start the config.
    let data = if picker.access == Access::Native {
        match load_data(args.session.as_deref(), env) {
            Ok(data) => data,
            Err(message) => {
                eprintln!("spidair choices: {message}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        CommandData::default()
    };
    match choices(name, &data) {
        Some(found) => {
            println!("{}", choices_json(&found));
            ExitCode::SUCCESS
        }
        None => ExitCode::from(2),
    }
}

/// The picker commands and whether each has native choices: `{"commands":[{"command":"/model","native":true,...}]}`.
fn list_json() -> Value {
    let commands: Vec<Value> = PICKERS
        .iter()
        .map(|p| {
            let reason = match p.access {
                Access::Reason(why) => Some(why),
                Access::Native | Access::Hidden => None,
            };
            json!({
                "command": format!("/{}", p.name),
                "kind": p.access.kind(),
                "native": p.access == Access::Native,
                "reason": reason,
            })
        })
        .collect();
    json!({ "commands": commands })
}

/// One picker's choices: `{"command":"/model","title":"Model","items":[{"label","detail","apply","current"}],"reason"}`.
fn choices_json(found: &Choices) -> Value {
    let items: Vec<Value> = found
        .items
        .iter()
        .map(|item| {
            json!({
                "label": item.label,
                "detail": item.detail,
                "apply": item.apply,
                "current": item.current,
            })
        })
        .collect();
    json!({
        "command": format!("/{}", found.name),
        "kind": found.kind,
        "title": found.title,
        "items": items,
        "reason": found.reason,
    })
}

/// The host's data for the pickers, read the way the interactive run reads it at start: the config with its models
/// and sign-ins, the session's model, thinking level and swarm mode.
fn load_data(session: Option<&Path>, env: &Env) -> Result<CommandData, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let dir = AgentDir::locate_in(env).map_err(|e| e.to_string())?;
        let mut config = Config::load(dir, env.clone()).map_err(|e| e.to_string())?;
        config.discover_models().await;
        register_llama_swap(&mut config, env).await;
        external_host::register_external(&mut config, env).await;

        let session = session
            .map(|path| Session::open(path).map_err(|e| format!("cannot open {}: {e}", path.display())))
            .transpose()?;
        let context = session
            .as_ref()
            .map(Session::build_context)
            .transpose()
            .map_err(|e| e.to_string())?;
        let saved = context
            .as_ref()
            .and_then(|c| c.model.as_ref())
            .map(|m| format!("{}/{}", m.provider, m.model_id));
        // A model the session names that the config cannot resolve falls back to the settings' model, as a start does.
        let resolved = match saved.as_deref().map(|p| config.resolve(Some(p))) {
            Some(Ok(resolved)) => resolved,
            _ => config.resolve(None).map_err(|e| e.to_string())?,
        };
        let thinking = context
            .as_ref()
            .and_then(|c| c.thinking_level.as_deref()?.parse::<ThinkingLevel>().ok())
            .unwrap_or(resolved.thinking);

        let available: Vec<Model> = config.available().into_iter().cloned().collect();
        let scope_ids = scope::initial(&config.settings().enabled_models, &config.available());
        let models = scope::panel_models(available, scope_ids.as_deref());
        Ok(CommandData {
            models: models.iter().map(model_info).collect(),
            current_model: Some(model_info(&resolved.model)),
            thinking: Some(thinking.as_str().to_owned()),
            thinking_levels: spidair_rpc::supported_thinking_levels(&resolved.model),
            leads_mode: session.as_ref().is_some_and(Session::leads_mode),
            ..CommandData::default()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_names_every_picker_with_a_slash_and_its_native_flag() {
        let list = list_json();
        let commands = list["commands"].as_array().expect("an array");
        assert_eq!(commands.len(), PICKERS.len());
        assert_eq!(
            commands[0],
            json!({"command": "/model", "kind": "native", "native": true, "reason": null})
        );
        let tree = commands
            .iter()
            .find(|c| c["command"] == "/tree")
            .expect("tree is listed");
        assert_eq!(tree["kind"], json!("reason"));
        assert_eq!(tree["native"], json!(false));
        assert!(tree["reason"].as_str().is_some_and(|r| r.contains("desktop")));
    }

    #[test]
    fn a_hidden_command_is_listed_as_hidden_with_no_reason() {
        let commands = list_json()["commands"].as_array().expect("an array").clone();
        for name in ["/resume", "/import"] {
            let hidden = commands
                .iter()
                .find(|c| c["command"] == name)
                .unwrap_or_else(|| panic!("{name} is listed"));
            assert_eq!(hidden["kind"], json!("hidden"), "{name}");
            assert_eq!(hidden["native"], json!(false), "{name}");
            assert_eq!(hidden["reason"], json!(null), "{name}");
        }
    }

    #[test]
    fn a_choice_is_a_label_detail_apply_and_current() {
        let found = Choices {
            name: "thinking",
            title: "Thinking level",
            items: vec![spidair_tui::commands::choices::Choice {
                label: "high".into(),
                detail: None,
                apply: "/thinking high".into(),
                current: true,
            }],
            kind: "native",
            reason: None,
        };
        assert_eq!(
            choices_json(&found),
            json!({
                "command": "/thinking",
                "kind": "native",
                "title": "Thinking level",
                "items": [{"label": "high", "detail": null, "apply": "/thinking high", "current": true}],
                "reason": null,
            })
        );
    }

    fn args(command: Option<&str>, list: bool) -> ChoicesArgs {
        ChoicesArgs {
            command: command.map(str::to_owned),
            list,
            session: None,
        }
    }

    /// An agent dir and home in `dir`, with the models catalog off so no test reaches the network.
    fn env_in(dir: &Path, extra: &[(&str, &str)]) -> Env {
        let agent = dir.join("agent");
        let home = dir.join("home");
        let mut vars = vec![
            ("HOME", home.to_string_lossy().into_owned()),
            ("SPIDAIR_AGENT_DIR", agent.to_string_lossy().into_owned()),
            ("SPIDAIR_MODELS_DEV_URL", "off".to_owned()),
        ];
        vars.extend(extra.iter().map(|(k, v)| (*k, (*v).to_owned())));
        Env::fixed(vars)
    }

    #[test]
    fn a_bare_run_without_a_command_or_list_is_a_usage_error() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(run_in(&args(None, false), &env_in(dir.path(), &[])), ExitCode::from(2));
    }

    #[test]
    fn an_unknown_command_is_a_usage_error() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            run_in(&args(Some("/nope"), false), &env_in(dir.path(), &[])),
            ExitCode::from(2)
        );
    }

    #[test]
    fn a_picker_without_native_choices_answers_without_reading_the_config() {
        let dir = tempfile::tempdir().unwrap();
        // The agent dir is never created: a run that read the config would fail, not answer with a reason.
        let env = env_in(dir.path(), &[]);
        assert_eq!(run_in(&args(Some("/tree"), false), &env), ExitCode::SUCCESS);
        assert_eq!(run_in(&args(Some("resume"), false), &env), ExitCode::SUCCESS);
    }

    #[test]
    fn a_native_picker_with_no_model_to_resolve_fails() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_in(dir.path(), &[]);
        assert_eq!(run_in(&args(Some("/model"), false), &env), ExitCode::FAILURE);
    }

    #[test]
    fn a_session_that_cannot_be_opened_fails_the_native_picker() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_in(dir.path(), &[("ANTHROPIC_API_KEY", "test-key")]);
        let mut missing = args(Some("thinking"), false);
        missing.session = Some(dir.path().join("no-such-session.jsonl"));
        assert_eq!(run_in(&missing, &env), ExitCode::FAILURE);
    }

    #[test]
    fn the_native_pickers_read_the_models_and_thinking_levels_of_the_config() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_in(dir.path(), &[("ANTHROPIC_API_KEY", "test-key")]);
        let data = load_data(None, &env).expect("a configured start");
        assert!(!data.models.is_empty(), "the signed-in provider's models are listed");
        assert!(data.current_model.is_some());
        assert!(data.thinking.is_some());
        assert_ne!(data.thinking_levels.len(), 0);
        assert!(!data.leads_mode);
        assert_eq!(run_in(&args(Some("/thinking"), false), &env), ExitCode::SUCCESS);
        assert_eq!(run_in(&args(Some("/swarm"), false), &env), ExitCode::SUCCESS);
    }
}
