//! Dispatch of one parsed command to its handler, and the commands the engine answers without state.
//!
//! Commands the engine cannot do yet get a failure whose text names the missing feature. Nothing answers with a
//! fake success.

use serde_json::json;
use spidair_budget::Limits;
use spidair_types::Message;

use super::Context;
use super::{compact, models, runs, sessions, state, usage};
use crate::notice::system_notice;
use crate::protocol::Command;

/// Runs `command` and writes its response (or responses, for a run's `started` reply followed by events).
pub(crate) async fn dispatch(cx: &Context, command: Command) {
    let name = command.name();
    let id = command.id().map(str::to_owned);
    let id = id.as_deref();
    match command {
        Command::Prompt {
            message,
            images,
            streaming_behavior,
            ..
        } => runs::prompt(cx, id, &message, images, streaming_behavior),
        Command::Steer { message, images, .. } => {
            runs::steer(cx, id, Message::User(runs::user_message(message, images)));
        }
        Command::FollowUp { message, images, .. } => {
            runs::follow_up(cx, id, Message::User(runs::user_message(message, images)));
        }
        Command::Abort { .. } => runs::abort(cx, id).await,
        Command::GetState { .. } => state::get_state(cx, id),
        Command::GetMessages { .. } => state::get_messages(cx, id),
        Command::GetSessionStats { .. } => state::session_stats(cx, id).await,
        Command::GetLastAssistantText { .. } => state::last_assistant_text(cx, id),
        Command::SetModel { provider, model_id, .. } => models::set_model(cx, id, &provider, &model_id).await,
        Command::GetAvailableModels { .. } => models::available_models(cx, id),
        Command::SetThinkingLevel { level, .. } => models::set_thinking_level(cx, id, level).await,
        Command::CycleThinkingLevel { .. } => models::cycle_thinking_level(cx, id).await,
        Command::GetAvailableThinkingLevels { .. } => models::available_thinking_levels(cx, id),
        // A request that waits for a usage window or a refusal is the engine's one retry a client can see: the abort ends it,
        // and the run with it.
        Command::AbortRetry { .. } => {
            if cx.agent.request_wait().is_some() {
                cx.agent.abort();
            }
            cx.ok(id, name, None);
        }
        // The waits follow the host's settings; turning them off over RPC changes nothing.
        Command::SetAutoRetry { enabled: false, .. } => cx.ok(id, name, None),
        // The engine exposes no slash commands, prompt templates or skills yet.
        Command::GetCommands { .. } => cx.ok(id, name, Some(json!({"commands": []}))),
        Command::Usage { .. } => usage::start(cx, id),
        Command::Notice { message, .. } => {
            cx.agent.tell(system_notice(message));
            cx.ok(id, name, None);
        }
        Command::Budget {
            max_turns,
            max_tokens,
            max_cost,
            ..
        } => {
            let limits = Limits {
                max_turns,
                max_tokens,
                max_cost_usd: max_cost,
            };
            match cx.host.set_run_limits(limits) {
                Ok(()) => cx.ok(id, name, None),
                Err(message) => cx.fail(id, name, &message),
            }
        }
        // The waits are set in the host's settings (`retry`), not by this command.
        Command::SetAutoRetry { enabled: true, .. } => unsupported(cx, id, name, "automatic retry"),
        // Automatic compaction follows the compaction settings of the host, not this command.
        Command::SetAutoCompaction { .. } => cx.fail(
            id,
            name,
            "set_auto_compaction is not supported over RPC: automatic compaction is set in the compaction settings",
        ),
        Command::Compact {
            custom_instructions, ..
        } => compact::start(cx, id, custom_instructions.as_ref()),
        Command::ClearQueue { .. } => sessions::clear_queue(cx, id),
        Command::SetSteeringMode { .. } => unsupported(cx, id, name, "selectable steering modes"),
        Command::SetFollowUpMode { .. } => unsupported(cx, id, name, "selectable follow-up modes"),
        Command::NewSession { .. } => sessions::new_session(cx, id).await,
        Command::SetSessionName { name: session_name, .. } => {
            sessions::set_session_name(cx, id, &session_name).await;
        }
    }
}

/// A failure for a command the engine cannot perform yet.
fn unsupported(cx: &Context, id: Option<&str>, command: &str, feature: &str) {
    cx.fail(
        id,
        command,
        &format!("{command} is not supported by the spidair engine yet: {feature} is not implemented"),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{Host, ServeInfo};
    use serde_json::Value;

    #[test]
    fn unsupported_text_names_the_command_and_the_feature() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let cx = Context {
            agent: spidair_agent::Agent::new(spidair_agent::AgentConfig::new(
                std::sync::Arc::new(NoProvider),
                spidair_types::Model::default(),
            )),
            info: std::sync::Mutex::new(ServeInfo {
                session_id: "s".into(),
                session_file: None,
                session_name: None,
            }),
            host: std::sync::Arc::new(NoHost),
            usage: None,
            dialogs: std::sync::Arc::new(crate::server::dialogs::Dialogs::new(tx.clone())),
            out: tx,
            compacting: std::sync::Arc::new(compact::Compacting::default()),
        };
        unsupported(&cx, Some("1"), "set_auto_retry", "automatic retry");
        let line = rx.try_recv().unwrap_or(Value::Null);
        assert_eq!(line["success"], false);
        assert_eq!(line["id"], "1");
        assert_eq!(
            line["error"],
            "set_auto_retry is not supported by the spidair engine yet: automatic retry is not implemented"
        );
    }

    struct NoProvider;

    impl spidair_types::Provider for NoProvider {
        fn stream(
            &self,
            _req: spidair_types::StreamRequest,
            _cancel: spidair_types::CancelToken,
        ) -> tokio::sync::mpsc::Receiver<spidair_types::AssistantEvent> {
            tokio::sync::mpsc::channel(1).1
        }
    }

    struct NoHost;

    impl Host for NoHost {
        fn available_models(&self) -> Vec<spidair_types::Model> {
            Vec::new()
        }

        fn provider_for(
            &self,
            _model: &spidair_types::Model,
        ) -> Result<std::sync::Arc<dyn spidair_types::Provider>, String> {
            Err("none".into())
        }
    }
}
