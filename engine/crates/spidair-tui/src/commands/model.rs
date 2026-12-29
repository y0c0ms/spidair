//! `/model [filter]`: switch the model (Pi: `/model` opens the selector, `/model <search>` switches on an exact match and
//! otherwise opens the selector filtered by the search). The selector is the two-pane `/model` panel
//! ([`crate::overlay::ModelPanel`]), Node's `openModels`.

use super::{Command, CommandData, CommandOutcome, ModelInfo};
use crate::app::AppCommand;
use crate::overlay::{ModelPanel, Overlay};

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "model",
    description: "Select the model",
    argument_hint: Some("[filter]"),
    inline: false,
    run,
};

fn run(args: &str, data: &CommandData) -> CommandOutcome {
    if data.models.is_empty() {
        return CommandOutcome::Notice("No models available: no provider has credentials.".into());
    }
    // `/model --subagent [filter]`: the same list, restricted to the models a subagent may run on.
    let (subagent, args) = match args.trim().strip_prefix("--subagent") {
        Some(rest) => (true, rest.trim()),
        None => (false, args),
    };
    let named: Vec<&ModelInfo> = data
        .models
        .iter()
        .filter(|m| (!subagent || m.subagent_capable()) && is_exact(args, m))
        .collect();
    // `openai/gpt-5` is the provider and its model before it is the bare id another provider lists under that name.
    let full: Vec<&ModelInfo> = named
        .iter()
        .copied()
        .filter(|m| args.eq_ignore_ascii_case(&format!("{}/{}", m.provider, m.id)))
        .collect();
    let exact = if full.is_empty() { named } else { full };
    if let [only] = exact.as_slice() {
        let model = only;
        return CommandOutcome::Send(if subagent {
            AppCommand::SetSubagentModel {
                provider: model.provider.clone(),
                model_id: model.id.clone(),
            }
        } else {
            switch(model)
        });
    }
    let panel = if subagent {
        ModelPanel::subagent(data, args)
    } else {
        ModelPanel::new(data, args)
    };
    CommandOutcome::Overlay(Box::new(Overlay::Model(panel)))
}

/// `provider/id` or a bare `id` (case-insensitive) is an exact reference, as Pi's `findExactModelReferenceMatch`. An
/// empty argument is never one.
fn is_exact(reference: &str, model: &ModelInfo) -> bool {
    // The same reference rule `subagentModels:` and the `subagent` tool use, so `/model --subagent openai/gpt-5`
    // matches the model that list would match.
    !reference.is_empty() && spidair_types::reference_names(reference, (model.provider.as_str(), model.id.as_str()))
}

fn switch(model: &ModelInfo) -> AppCommand {
    AppCommand::SetModel {
        provider: model.provider.clone(),
        model_id: model.id.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(provider: &str, id: &str) -> ModelInfo {
        ModelInfo {
            provider: provider.into(),
            id: id.into(),
            label: format!("{id} label"),
            ..ModelInfo::default()
        }
    }

    fn data() -> CommandData {
        CommandData {
            models: vec![
                info("anthropic", "claude-sonnet-4"),
                info("openai", "gpt-5"),
                info("llama-swap", "gpt-5"),
            ],
            current_model: Some(info("anthropic", "claude-sonnet-4")),
            ..CommandData::default()
        }
    }

    /// [`data`] with every model marked `[sub]`, the only models `/model --subagent` offers.
    fn marked() -> CommandData {
        let mut data = data();
        for m in &mut data.models {
            m.subagent = Some(true);
        }
        data
    }

    fn switch_to(provider: &str, id: &str) -> AppCommand {
        AppCommand::SetModel {
            provider: provider.into(),
            model_id: id.into(),
        }
    }

    /// The title of the panel the outcome opens, with the filter it was given.
    fn panel_title(outcome: CommandOutcome) -> String {
        use crate::overlay::Panel;
        let CommandOutcome::Overlay(overlay) = outcome else {
            panic!("expected an overlay")
        };
        let Overlay::Model(panel) = *overlay else {
            panic!("expected the model panel")
        };
        // The title and the typed filter (the filter row), as one line.
        match panel.filter_text().filter(|f| !f.is_empty()) {
            Some(filter) => format!("{}  filter: {filter}", panel.title()),
            None => panel.title(),
        }
    }

    #[test]
    fn no_argument_opens_the_panel_unfiltered() {
        assert_eq!(panel_title(run("", &data())), "Models");
    }

    #[test]
    fn no_argument_without_models_is_a_notice() {
        let outcome = run("", &CommandData::default());
        assert!(
            matches!(outcome, CommandOutcome::Notice(ref t) if t.contains("No models")),
            "{outcome:?}"
        );
    }

    #[test]
    fn provider_and_id_switch_at_once() {
        assert_eq!(
            run("openai/gpt-5", &data()),
            CommandOutcome::Send(switch_to("openai", "gpt-5"))
        );
        assert_eq!(
            run("ANTHROPIC/Claude-Sonnet-4", &data()),
            CommandOutcome::Send(switch_to("anthropic", "claude-sonnet-4"))
        );
    }

    #[test]
    fn a_bare_unique_id_switches() {
        assert_eq!(
            run("claude-sonnet-4", &data()),
            CommandOutcome::Send(switch_to("anthropic", "claude-sonnet-4"))
        );
    }

    #[test]
    fn a_bare_id_on_several_providers_opens_the_panel_filtered_by_it() {
        assert_eq!(panel_title(run("gpt-5", &data())), "Models  filter: gpt-5");
    }

    #[test]
    fn a_partial_filter_opens_the_panel_filtered() {
        assert_eq!(panel_title(run("sonnet", &data())), "Models  filter: sonnet");
    }

    #[test]
    fn no_match_opens_the_panel_filtered_too() {
        assert_eq!(panel_title(run("nope", &data())), "Models  filter: nope");
    }

    /// `/model --subagent`: the picker opens on the marked models, and an exact reference sets the subagents' default
    /// model instead of the chat's.
    #[test]
    fn the_subagent_flag_opens_the_subagent_list() {
        assert_eq!(panel_title(run("--subagent", &marked())), "Models · subagent");
        assert_eq!(
            panel_title(run("--subagent sonnet", &marked())),
            "Models · subagent  filter: sonnet"
        );
        assert_eq!(
            run("--subagent openai/gpt-5", &marked()),
            CommandOutcome::Send(AppCommand::SetSubagentModel {
                provider: "openai".into(),
                model_id: "gpt-5".into(),
            })
        );
    }

    /// A model that is not marked `[sub]` is never offered or switched to by `/model --subagent`.
    #[test]
    fn the_subagent_list_skips_an_unmarked_model() {
        let mut data = marked();
        data.models[0].subagent = None;
        assert_eq!(
            panel_title(run("--subagent anthropic/claude-sonnet-4", &data)),
            "Models · subagent  filter: anthropic/claude-sonnet-4",
            "an incapable exact match opens the (empty) list instead of switching"
        );
        assert_eq!(
            run("anthropic/claude-sonnet-4", &data),
            CommandOutcome::Send(switch_to("anthropic", "claude-sonnet-4")),
            "the chat list is unchanged: the flag only restricts subagent picks"
        );
    }

    #[test]
    fn the_table_row_has_the_name_and_hint() {
        assert_eq!(COMMAND.name, "model");
        assert_eq!(COMMAND.argument_hint, Some("[filter]"));
    }

    #[test]
    fn a_full_name_wins_over_the_same_text_as_another_providers_id() {
        let mut data = data();
        data.models.push(info("openrouter", "openai/gpt-5"));
        assert!(matches!(run("openai/gpt-5", &data), CommandOutcome::Send(c) if c == switch_to("openai", "gpt-5")));
        assert!(matches!(
            run("openrouter/openai/gpt-5", &data),
            CommandOutcome::Send(c) if c == switch_to("openrouter", "openai/gpt-5")
        ));
    }
}
