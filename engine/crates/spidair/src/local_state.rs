//! The prompt frame's state item for a local model: llama-swap's own `GET /running` says whether the current model is
//! `starting` or `stopping`, and the frame says so instead of the model looking idle (the Node build's
//! `spidair:model-state` channel over node-guard's `decide`). Only a local provider is polled; every other model costs
//! nothing and asks nobody.
//!
//! Read-only: one GET per tick, a 1 s timeout, no llama-swap needed (a server that is gone clears the state).

use std::path::Path;
use std::time::Duration;

use spidair::config::Env;
use spidair_agent::Agent;
use spidair_models::llama_swap::{RUNTIME_TIMEOUT, RunningModel, State, load_saved, running, state_of};
use spidair_tui::app::UiRequest;
use spidair_tui::prompt_frame::{ModelState, StateName};
use tokio::sync::mpsc::UnboundedSender;

/// The provider whose models are local (Node's `LOCAL_PROVIDERS`).
pub(crate) const LOCAL_PROVIDER: &str = "llama-swap";

/// How often `/running` is read while a local model is in use.
const POLL: Duration = Duration::from_secs(5);

/// The frame's state for llama-swap's `state`: `starting` says `loading` with the server's word, `stopping` says
/// `stopping`; a ready or unknown state shows nothing (the model looks idle again).
pub(crate) fn state_item(state: Option<State>) -> Option<ModelState> {
    match state? {
        State::Starting => Some(ModelState {
            state: StateName::Loading,
            detail: Some("starting (llama-swap)".to_owned()),
        }),
        State::Stopping => Some(ModelState {
            state: StateName::Stopping,
            detail: Some("llama-swap".to_owned()),
        }),
        State::Ready | State::Other => None,
    }
}

/// The state of `model` in a `/running` list.
fn from_list(running: &[RunningModel], model: &str) -> Option<ModelState> {
    state_item(state_of(running, model))
}

/// The state the frame should show now: nothing unless the current model's provider is local and the server answers.
async fn probe(config_file: &Path, provider: &str, model: &str) -> Option<ModelState> {
    if provider != LOCAL_PROVIDER {
        return None;
    }
    let saved = load_saved(config_file).ok().flatten()?;
    let list = running(&saved.base_url, RUNTIME_TIMEOUT).await.ok()?;
    from_list(&list, model)
}

/// Polls `/running` until the task is dropped, sending the frame's state when it changes. The current model is read
/// every tick, so `/model` switching to (or away from) a local model is followed.
pub(crate) fn watch(ui: UnboundedSender<UiRequest>, agent: Agent, env: &Env) {
    let config_file = crate::skills::config_path(env);
    tokio::spawn(async move {
        let mut last: Option<ModelState> = None;
        let mut tick = tokio::time::interval(POLL);
        loop {
            tick.tick().await;
            let model = agent.config().model;
            let state = probe(&config_file, &model.provider, &model.id).await;
            if state != last {
                ui.send(UiRequest::SetModelState(state.clone())).ok();
                last = state;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_starting_model_says_so_and_a_ready_one_shows_nothing() {
        let starting = state_item(Some(State::Starting)).expect("a state");
        assert_eq!(starting.state, StateName::Loading);
        assert_eq!(starting.detail.as_deref(), Some("starting (llama-swap)"));
        let stopping = state_item(Some(State::Stopping)).expect("a state");
        assert_eq!(stopping.state, StateName::Stopping);
        assert_eq!(stopping.detail.as_deref(), Some("llama-swap"));
        assert_eq!(state_item(Some(State::Ready)), None, "idle looks idle");
        assert_eq!(state_item(Some(State::Other)), None);
        assert_eq!(state_item(None), None);
    }

    #[test]
    fn the_list_entry_of_the_current_model_is_used() {
        let list = vec![
            RunningModel {
                model: "qwen3-8b".into(),
                state: "ready".into(),
                ttl: Some(300),
                cmd: None,
            },
            RunningModel {
                model: "inkling-2-mini".into(),
                state: "starting".into(),
                ttl: None,
                cmd: None,
            },
        ];
        assert_eq!(from_list(&list, "qwen3-8b"), None);
        assert_eq!(
            from_list(&list, "inkling-2-mini").map(|s| s.state),
            Some(StateName::Loading)
        );
        assert_eq!(
            from_list(&list, "other"),
            None,
            "a model the server does not run is idle"
        );
    }
}
