//! Models and thinking levels: `set_model`, `get_available_models`, and the three thinking-level commands.
//!
//! The thinking-level rules are Pi's (`@earendil-works/pi-ai` `getSupportedThinkingLevels` and `clampThinkingLevel`):
//! a non-reasoning model has only `off`; `xhigh` and `max` are offered only when the model's `thinkingLevelMap`
//! names them; a level mapped to `null` is unsupported; a requested level the model lacks is clamped upwards,
//! then downwards.

use serde_json::json;
use spidair_types::{Model, ThinkingLevel};

use spidair_agent::Agent;

use super::{Context, Host, to_json};

/// `set_model`: switches to a model of the host's catalogue, with the provider that serves it (Pi's `setModel`).
///
/// Pi's order (`core/agent-session.js`, `setModel`): the provider must be buildable (else the failure is answered and
/// nothing changes); the switch is recorded in the session (`model_change`, and `thinking_level_change` when the
/// clamped level differs); then the provider and the model are set together and the thinking level is clamped to the
/// new model (Pi's `setThinkingLevel`). A failed record also leaves the agent as it was.
pub(crate) async fn set_model(cx: &Context, id: Option<&str>, provider: &str, model_id: &str) {
    let found = cx
        .host
        .available_models()
        .into_iter()
        .find(|m| m.provider == provider && m.id == model_id);
    let Some(model) = found else {
        return cx.fail(id, "set_model", &format!("Model not found: {provider}/{model_id}"));
    };
    let built = match cx.host.provider_for(&model) {
        Ok(built) => built,
        Err(message) => return cx.fail(id, "set_model", &message),
    };
    let thinking = clamp(&model, cx.agent.config().thinking);
    // Compared with the choice the session file holds, not with the level sent: a model that lacks the choice sends
    // another one.
    let changed = (thinking != cx.agent.chosen_thinking()).then_some(thinking);
    if let Err(message) = cx.host.record_model(&model.provider, &model.id, changed).await {
        return cx.fail(id, "set_model", &message);
    }
    cx.agent.set_selection(built, model.clone());
    cx.agent.set_thinking(thinking);
    cx.ok(id, "set_model", Some(to_json(&model)));
}

/// Switches `agent` to the model `provider/model_id` of the host's catalogue, as `set_model` does, for the RPC protocol
/// and the interactive mode alike. Returns the model, or the message the failure is reported with.
///
/// The provider comes first: if the host cannot build it (no credentials), the failure is returned and the agent keeps
/// its model and provider. Otherwise the agent gets the provider and the model together (`set_selection`), so a request
/// never sees the new provider with the old model id, or the reverse. The level the user chose is kept: a model that lacks
/// it sends the nearest one it has ([`sent_level`]), and the next model that has it sends the choice again. (`set_model`
/// follows Pi instead: there the clamped level is the new choice.)
pub fn switch_model(agent: &Agent, host: &dyn Host, provider: &str, model_id: &str) -> Result<Model, String> {
    let found = host
        .available_models()
        .into_iter()
        .find(|m| m.provider == provider && m.id == model_id);
    let Some(model) = found else {
        return Err(format!("Model not found: {provider}/{model_id}"));
    };
    let built = host.provider_for(&model)?;
    agent.set_selection(built, model.clone());
    let chosen = agent.chosen_thinking();
    agent.set_thinking_as(chosen, sent_level(&model, chosen));
    Ok(model)
}

/// `get_available_models`: the host's catalogue.
pub(crate) fn available_models(cx: &Context, id: Option<&str>) {
    let models = cx.host.available_models();
    cx.ok(id, "get_available_models", Some(json!({"models": to_json(&models)})));
}

/// `set_thinking_level`: the level is clamped to what the current model supports (Pi's `setThinkingLevel`).
pub(crate) async fn set_thinking_level(cx: &Context, id: Option<&str>, level: ThinkingLevel) {
    let level = clamp(&cx.agent.config().model, level);
    match apply_thinking(cx, level).await {
        Ok(()) => cx.ok(id, "set_thinking_level", None),
        Err(message) => cx.fail(id, "set_thinking_level", &message),
    }
}

/// The refusal of a chosen level that the session's cached requests cannot take. Once the session's first request is sent
/// its request effort is fixed, and a change to or from off would add or remove the model's reasoning parameter
/// (`spidair_provider::off_changes_the_request`), which a request cannot take once it is sent: such a change is refused,
/// and nothing is recorded. `None` when the change is allowed here (the models whose effort cannot change are refused by
/// `fixed_effort_refusal`).
fn refusal(agent: &Agent, level: ThinkingLevel) -> Option<String> {
    off_refusal(&agent.config().model, agent.request_thinking()?, level)
}

/// The refusal of `level` on `model` when the session's requests were sent at `effort` and the change turns thinking on or
/// off (see `refusal`): also for a level given at startup, before there is an agent.
pub fn off_refusal(model: &Model, effort: ThinkingLevel, level: ThinkingLevel) -> Option<String> {
    let crosses_off = (effort == ThinkingLevel::Off) != (level == ThinkingLevel::Off);
    if !crosses_off || !spidair_provider::off_changes_the_request(model) {
        return None;
    }
    let (turn, how) = if level == ThinkingLevel::Off {
        ("off", "on, and a message can't remove the reasoning parameter")
    } else {
        (
            "on",
            "off, and a message can't add the reasoning parameter that thinking needs",
        )
    };
    Some(format!(
        "Thinking can't be turned {turn} in the middle of this session ({}/{}): its requests were sent with thinking {how}. \
         Choose it again after the next compaction or in a new session.",
        model.provider, model.id
    ))
}

/// The refusal of a level change that the request effort fixed by the session's first request would not take, in the modes
/// with no question channel (RPC and print). A model with neither the mid-conversation markers nor a level change that
/// keeps its cache (`levelChangeKeepsCache`) keeps that effort, so the change would be accepted and not applied. The
/// interactive mode asks before such a change instead (see the interactive `predicted_bust`). `None` before the first
/// request (`fixed` false), for a change to the level already set, and for a model that takes the change.
pub fn fixed_effort_refusal(model: &Model, fixed: bool, before: ThinkingLevel, level: ThinkingLevel) -> Option<String> {
    if !fixed
        || level == before
        || spidair_provider::takes_mid_convo_effort(model)
        || spidair_provider::keeps_cache_on_level_change(model)
    {
        return None;
    }
    Some(format!(
        "Thinking can't be changed to {} in the middle of this session ({}/{}): this provider cannot change the thinking \
         level mid-session without re-reading the cached prompt; start a new session or compact first.",
        level.as_str(),
        model.provider,
        model.id
    ))
}

/// Sets the thinking level, recording the change in the session when the level differs (Pi appends the entry only on
/// a change). A refused change, or a failed record, leaves the level as it was.
///
/// No request goes out meanwhile (`Agent::hold_requests`). One sent with the old level would fix it, and the command would
/// answer success for a level that no request sends; one sent with a level that then cannot be recorded would fix the new one,
/// and the old one could not come back without re-reading the cached prompt (operator rule #53).
async fn apply_thinking(cx: &Context, level: ThinkingLevel) -> Result<(), String> {
    let _held = cx.agent.hold_requests().await;
    let (before, chosen) = (cx.agent.config().thinking, cx.agent.chosen_thinking());
    let effort = cx.agent.request_thinking();
    let applied = set_thinking_unless_fixed(&cx.agent, level)?;
    // Against the choice, not the level sent: they differ on a model that lacks the choice.
    if applied == chosen {
        return Ok(());
    }
    cx.host.record_thinking(applied).await.inspect_err(|_| {
        // As it was, the request effort too: no request has gone out since. On a model that lacks the chosen level both are kept.
        cx.agent.set_thinking_as(chosen, before);
        cx.agent.set_request_thinking(effort);
    })
}

/// The level `set_thinking` would set: clamped to what the model supports, or the refusal when the session's cached
/// requests cannot take the change (see `refusal`). Changes nothing, so the interactive mode can ask before it applies.
pub fn checked_thinking(agent: &Agent, level: ThinkingLevel) -> Result<ThinkingLevel, String> {
    let level = clamp(&agent.config().model, level);
    match refusal(agent, level) {
        Some(message) => Err(message),
        None => Ok(level),
    }
}

/// Sets `agent`'s thinking level, clamped to what its model supports (Pi's `setThinkingLevel`). Returns the level set,
/// or the refusal when the session's cached requests cannot take the change (see `refusal`). Shared by the RPC protocol
/// and the interactive mode.
///
/// The request effort is fixed by the session's first request, so a change reaches the next request in one of three ways: a
/// model that takes mid-conversation effort sends the level with each request (its markers carry it) and keeps its fixed
/// effort; a model whose level change keeps its cache (`levelChangeKeepsCache`) takes the new level as its fixed effort, so
/// the next request sends it; any other model keeps the fixed effort. For such a model this function still takes the level (it
/// refuses only a change to or from off): a caller asks the operator first (the TUI, see the interactive `predicted_bust`)
/// or uses [`set_thinking_unless_fixed`] (RPC and print).
pub fn set_thinking(agent: &Agent, level: ThinkingLevel) -> Result<ThinkingLevel, String> {
    let level = clamp(&agent.config().model, level);
    agent.change_thinking(level, |model, effort, _| off_refusal(model, effort?, level))?;
    Ok(level)
}

/// [`set_thinking`], refused also when the effort of the session's requests is fixed and the model does not take another one
/// (see [`fixed_effort_refusal`]): the level would be accepted and never sent.
pub fn set_thinking_unless_fixed(agent: &Agent, level: ThinkingLevel) -> Result<ThinkingLevel, String> {
    let level = clamp(&agent.config().model, level);
    agent.change_thinking(level, |model, effort, before| {
        off_refusal(model, effort?, level).or_else(|| fixed_effort_refusal(model, true, before, level))
    })?;
    Ok(level)
}

/// `get_available_thinking_levels`: the levels of the current model, lowest first.
pub(crate) fn available_thinking_levels(cx: &Context, id: Option<&str>) {
    let levels: Vec<&str> = supported_thinking_levels(&cx.agent.config().model)
        .iter()
        .map(|l| l.as_str())
        .collect();
    cx.ok(id, "get_available_thinking_levels", Some(json!({"levels": levels})));
}

/// `cycle_thinking_level`: the next supported level, wrapping around. `null` when the model has no choice to make.
pub(crate) async fn cycle_thinking_level(cx: &Context, id: Option<&str>) {
    let cfg = cx.agent.config();
    let levels = supported_thinking_levels(&cfg.model);
    if levels.len() <= 1 {
        return cx.ok(id, "cycle_thinking_level", Some(serde_json::Value::Null));
    }
    let current = levels.iter().position(|l| *l == cfg.thinking);
    let next = levels[current.map_or(0, |i| (i + 1) % levels.len())];
    match apply_thinking(cx, next).await {
        Ok(()) => cx.ok(id, "cycle_thinking_level", Some(json!({"level": next.as_str()}))),
        Err(message) => cx.fail(id, "cycle_thinking_level", &message),
    }
}

pub use spidair_types::supported_thinking_levels;

/// The level a request of `model` sends when `level` is chosen: a reasoning model that lacks the level sends the nearest one
/// it has (`off` on a model that always thinks is its lowest level). A model without reasoning sends none, so the choice is
/// kept for the next model.
#[must_use]
pub fn sent_level(model: &Model, level: ThinkingLevel) -> ThinkingLevel {
    if model.reasoning { clamp(model, level) } else { level }
}

/// `level` if `model` supports it; else the nearest supported level above it, then below it (Pi's
/// `clampThinkingLevel`).
pub(crate) fn clamp(model: &Model, level: ThinkingLevel) -> ThinkingLevel {
    let available = supported_thinking_levels(model);
    if available.contains(&level) {
        return level;
    }
    let all = ThinkingLevel::ALL;
    let Some(index) = all.iter().position(|l| *l == level) else {
        return available.first().copied().unwrap_or(ThinkingLevel::Off);
    };
    all[index..]
        .iter()
        .chain(all[..index].iter().rev())
        .find(|l| available.contains(l))
        .copied()
        .unwrap_or(ThinkingLevel::Off)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn reasoner(map: &[(&str, Option<&str>)]) -> Model {
        let map: BTreeMap<String, Option<String>> = map
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.map(str::to_owned)))
            .collect();
        Model {
            reasoning: true,
            thinking_level_map: Some(map),
            ..Model::default()
        }
    }

    #[test]
    fn non_reasoning_models_only_have_off() {
        assert_eq!(supported_thinking_levels(&Model::default()), vec![ThinkingLevel::Off]);
        assert_eq!(clamp(&Model::default(), ThinkingLevel::High), ThinkingLevel::Off);
    }

    #[test]
    fn the_sent_level_is_the_nearest_supported_one_and_a_model_without_reasoning_keeps_the_choice() {
        let always_thinks = reasoner(&[("off", None), ("minimal", None)]);
        assert_eq!(sent_level(&always_thinks, ThinkingLevel::Off), ThinkingLevel::Low);
        assert_eq!(sent_level(&always_thinks, ThinkingLevel::High), ThinkingLevel::High);
        assert_eq!(sent_level(&Model::default(), ThinkingLevel::High), ThinkingLevel::High);
    }

    #[test]
    fn xhigh_and_max_need_an_explicit_map_entry() {
        let plain = Model {
            reasoning: true,
            ..Model::default()
        };
        assert_eq!(supported_thinking_levels(&plain).len(), 5);
        let mapped = reasoner(&[("xhigh", Some("x"))]);
        let levels = supported_thinking_levels(&mapped);
        assert!(levels.contains(&ThinkingLevel::Xhigh));
        assert!(!levels.contains(&ThinkingLevel::Max));
    }

    /// A provider nothing here asks: these tests only read the thinking level.
    struct Idle;

    impl spidair_types::Provider for Idle {
        fn stream(
            &self,
            _req: spidair_types::StreamRequest,
            _cancel: spidair_types::CancelToken,
        ) -> tokio::sync::mpsc::Receiver<spidair_types::AssistantEvent> {
            tokio::sync::mpsc::channel(1).1
        }
    }

    /// An agent on `model` whose request effort is `effort` (`None`: no request sent yet).
    fn agent_with(model: Model, effort: Option<ThinkingLevel>) -> Agent {
        let agent = Agent::new(spidair_agent::AgentConfig::new(std::sync::Arc::new(Idle), model));
        agent.set_request_thinking(effort);
        agent
    }

    /// The interactive mode asks before it applies a level: the check says which level a change would set, or why it is
    /// refused, and sets nothing.
    #[test]
    fn a_level_is_checked_without_being_applied() {
        let agent = agent_with(
            Model {
                reasoning: true,
                api: "anthropic-messages".into(),
                ..Model::default()
            },
            Some(ThinkingLevel::Medium),
        );
        let before = agent.config().thinking;
        for level in [ThinkingLevel::Low, ThinkingLevel::High] {
            assert_eq!(checked_thinking(&agent, level), Ok(level));
        }
        let refused = checked_thinking(&agent, ThinkingLevel::Off).expect_err("refused");
        assert!(refused.starts_with("Thinking can't be turned off"), "{refused}");
        assert_eq!(agent.config().thinking, before);
    }

    #[test]
    fn a_change_to_or_from_off_is_refused_once_the_effort_is_fixed() {
        let anthropic = Model {
            reasoning: true,
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            id: "claude-opus-5-5".into(),
            ..Model::default()
        };
        // Sent with thinking off: turning it on would add the reasoning parameter.
        let off = agent_with(anthropic.clone(), Some(ThinkingLevel::Off));
        let refused = set_thinking(&off, ThinkingLevel::High).expect_err("refused");
        assert!(
            refused
                .starts_with("Thinking can't be turned on in the middle of this session (anthropic/claude-opus-5-5)"),
            "{refused}"
        );
        assert!(
            refused.ends_with("Choose it again after the next compaction or in a new session."),
            "{refused}"
        );
        assert_eq!(
            off.config().thinking,
            ThinkingLevel::Off,
            "a refused change changes nothing"
        );
        // Sent with thinking on: turning it off would remove the parameter.
        let high = agent_with(anthropic.clone(), Some(ThinkingLevel::High));
        assert!(
            set_thinking(&high, ThinkingLevel::Off)
                .expect_err("refused")
                .contains("turned off")
        );
        // Between two levels above off the change is not refused here: `fixed_effort_refusal` decides it.
        assert_eq!(set_thinking(&high, ThinkingLevel::Medium), Ok(ThinkingLevel::Medium));
        // Before the first request nothing is fixed.
        assert_eq!(
            set_thinking(&agent_with(anthropic, None), ThinkingLevel::High),
            Ok(ThinkingLevel::High)
        );
        // The external providers send the level as a value in every request: no refusal.
        let external = Model {
            reasoning: true,
            api: "external".into(),
            ..Model::default()
        };
        assert_eq!(
            set_thinking(&agent_with(external, Some(ThinkingLevel::Off)), ThinkingLevel::High),
            Ok(ThinkingLevel::High)
        );
    }

    #[test]
    fn a_level_change_reaches_the_next_request_by_the_path_of_its_model() {
        let keeping_model = |fixed: Option<ThinkingLevel>| {
            let mut m = reasoner(&[]);
            m.compat = Some(serde_json::json!({"levelChangeKeepsCache": true}));
            agent_with(m, fixed)
        };
        // A model whose level change keeps its cache: the new level is the fixed effort, so the next request sends it.
        let keeps = keeping_model(Some(ThinkingLevel::Medium));
        assert_eq!(set_thinking(&keeps, ThinkingLevel::High), Ok(ThinkingLevel::High));
        assert_eq!(keeps.request_thinking(), Some(ThinkingLevel::High));
        // A model that takes mid-conversation effort: the markers carry the level, the fixed effort stays.
        let mut native = reasoner(&[]);
        native.api = "anthropic-messages".into();
        native.compat = Some(serde_json::json!({"supportsMidConvoEffort": true}));
        let markers = agent_with(native, Some(ThinkingLevel::Medium));
        assert_eq!(set_thinking(&markers, ThinkingLevel::High), Ok(ThinkingLevel::High));
        assert_eq!(markers.request_thinking(), Some(ThinkingLevel::Medium));
        // Any other model: the shared path (the TUI asks first, and restores a resumed level) sets the level, and the
        // fixed effort stays; the RPC protocol refuses such a change (see `fixed_effort_refusal`).
        let fixed = agent_with(reasoner(&[]), Some(ThinkingLevel::Medium));
        assert_eq!(set_thinking(&fixed, ThinkingLevel::High), Ok(ThinkingLevel::High));
        assert_eq!(fixed.request_thinking(), Some(ThinkingLevel::Medium));
        // Nothing fixed yet: nothing is set here, the first request reads the level.
        let unfixed = keeping_model(None);
        assert_eq!(set_thinking(&unfixed, ThinkingLevel::High), Ok(ThinkingLevel::High));
        assert_eq!(unfixed.request_thinking(), None);
    }

    #[test]
    fn a_level_change_a_fixed_effort_cannot_take_is_refused_for_rpc_and_print() {
        let plain = reasoner(&[]);
        assert_eq!(
            fixed_effort_refusal(&plain, false, ThinkingLevel::Medium, ThinkingLevel::High),
            None,
            "before the first request nothing is fixed"
        );
        assert_eq!(
            fixed_effort_refusal(&plain, true, ThinkingLevel::Medium, ThinkingLevel::Medium),
            None,
            "the same level is not a change"
        );
        let mut keeps = reasoner(&[]);
        keeps.compat = Some(serde_json::json!({"levelChangeKeepsCache": true}));
        assert_eq!(
            fixed_effort_refusal(&keeps, true, ThinkingLevel::Medium, ThinkingLevel::High),
            None
        );
        let mut native = reasoner(&[]);
        native.api = "anthropic-messages".into();
        native.compat = Some(serde_json::json!({"supportsMidConvoEffort": true}));
        assert_eq!(
            fixed_effort_refusal(&native, true, ThinkingLevel::Medium, ThinkingLevel::High),
            None
        );
        native.api = "openai-responses".into();
        assert_eq!(
            fixed_effort_refusal(&native, true, ThinkingLevel::Medium, ThinkingLevel::High),
            None,
            "a Responses model takes the level as a configuration update"
        );
        let message = fixed_effort_refusal(&plain, true, ThinkingLevel::Medium, ThinkingLevel::High)
            .expect("a model without a cache-safe switch is refused");
        assert!(message.contains("start a new session or compact first"), "{message}");
    }

    #[test]
    fn null_mapping_removes_a_level_and_clamp_moves_to_the_nearest() {
        let model = reasoner(&[("high", None)]);
        assert!(!supported_thinking_levels(&model).contains(&ThinkingLevel::High));
        assert_eq!(clamp(&model, ThinkingLevel::High), ThinkingLevel::Medium);
        assert_eq!(clamp(&model, ThinkingLevel::Max), ThinkingLevel::Medium);
    }
}
