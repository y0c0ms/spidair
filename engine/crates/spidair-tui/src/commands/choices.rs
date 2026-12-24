//! The choices of the commands that open a picker when they are sent bare (`/model`, `/thinking`, `/swarm`, ...): what a
//! client shows instead of the picker. Each choice carries the complete command text that applies it without a picker
//! ([`Choice::apply`]), so a client only sends that text. [`PICKERS`] is the inventory: the commands that need a choice
//! when sent bare, each one of three [`Access`] kinds.

use super::{CommandData, SwarmMode};

/// The note a remote client shows for a hidden command: the machine page covers it.
pub const HIDDEN_NOTE: &str = "not available from the phone: use the machine page";

/// How a picker command reaches a remote client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Its choices are listed by [`choices`].
    Native,
    /// It opens a picker a remote client cannot offer; the string says why.
    Reason(&'static str),
    /// It does not exist for a remote client (the machine page covers it): it is not offered anywhere.
    Hidden,
}

impl Access {
    /// The kind the inventory and the choices name: `native`, `reason` or `hidden`.
    pub fn kind(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Reason(_) => "reason",
            Self::Hidden => "hidden",
        }
    }
}

/// A command that opens a picker or a panel when sent bare.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickerCommand {
    /// The name after the slash (`model` for `/model`).
    pub name: &'static str,
    /// The title of its choices.
    pub title: &'static str,
    /// How a remote client reaches it.
    pub access: Access,
}

/// The commands that need a choice when sent bare: the single source of truth for the picker commands.
pub const PICKERS: &[PickerCommand] = &[
    PickerCommand {
        name: "model",
        title: "Model",
        access: Access::Native,
    },
    PickerCommand {
        name: "thinking",
        title: "Thinking level",
        access: Access::Native,
    },
    PickerCommand {
        name: "swarm",
        title: "Swarm mode",
        access: Access::Native,
    },
    PickerCommand {
        name: "leads",
        title: "Swarm mode",
        access: Access::Native,
    },
    PickerCommand {
        name: "settings",
        title: "Settings",
        access: Access::Reason("the settings panel edits values one by one: change them on the desktop"),
    },
    PickerCommand {
        name: "resume",
        title: "Resume",
        access: Access::Hidden,
    },
    PickerCommand {
        name: "import",
        title: "Import",
        access: Access::Hidden,
    },
    PickerCommand {
        name: "import-providers",
        title: "Import providers",
        access: Access::Reason("imports keys from other tools' files: only on the desktop"),
    },
    PickerCommand {
        name: "login",
        title: "Login",
        access: Access::Reason("sign-in asks in the terminal (a browser or a pasted code): sign in on the desktop"),
    },
    PickerCommand {
        name: "tree",
        title: "Tree",
        access: Access::Reason("chooses a message of this branch to go back to: only on the desktop"),
    },
    PickerCommand {
        name: "revert",
        title: "Revert",
        access: Access::Reason("goes back to before the last prompt and edits it: only on the desktop"),
    },
    PickerCommand {
        name: "rewind",
        title: "Rewind",
        access: Access::Reason("puts files back to an earlier turn: only on the desktop"),
    },
    PickerCommand {
        name: "trust",
        title: "Trust",
        access: Access::Reason("the folder's trust decision is made on the desktop"),
    },
    PickerCommand {
        name: "update",
        title: "Update",
        access: Access::Reason("installs a release: only on the desktop"),
    },
];

/// One choice of a picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// What is listed.
    pub label: String,
    /// Shown under the label (a provider, a layer description).
    pub detail: Option<String>,
    /// The complete command text that applies this choice without a picker (`/model anthropic/claude-opus-5-5`).
    pub apply: String,
    /// The value in use now.
    pub current: bool,
}

/// The choices of one picker command. `kind` is its [`Access::kind`]; `reason` says why there are none when set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choices {
    /// The command name, without the slash.
    pub name: &'static str,
    /// The title of the choices.
    pub title: &'static str,
    /// The choices, in the picker's order.
    pub items: Vec<Choice>,
    /// The command's [`Access::kind`]: `native`, `reason` or `hidden`.
    pub kind: &'static str,
    /// Why there are no choices: the command has no native list, or the list is empty.
    pub reason: Option<String>,
}

/// The choices of the picker command `name` (without the slash) for the host's data; `None` when `name` is not in
/// [`PICKERS`].
pub fn choices(name: &str, data: &CommandData) -> Option<Choices> {
    let picker = PICKERS.iter().find(|p| p.name == name)?;
    let (items, reason) = match (picker.access, picker.name) {
        (Access::Native, "model") => (model_choices(data), None),
        (Access::Native, "thinking") => thinking_choices(data),
        (Access::Native, "swarm" | "leads") => (swarm_choices(data), None),
        (Access::Native, _) => (Vec::new(), None),
        (Access::Reason(why), _) => (Vec::new(), Some(why.to_owned())),
        (Access::Hidden, _) => (Vec::new(), Some(HIDDEN_NOTE.to_owned())),
    };
    let reason = reason.or_else(|| {
        items
            .is_empty()
            .then(|| format!("no {} to choose", picker.title.to_lowercase()))
    });
    Some(Choices {
        name: picker.name,
        title: picker.title,
        items,
        kind: picker.access.kind(),
        reason,
    })
}

fn model_choices(data: &CommandData) -> Vec<Choice> {
    data.models
        .iter()
        .map(|model| Choice {
            label: model.label.clone(),
            detail: Some(model.provider.clone()),
            apply: format!("/model {}/{}", model.provider, model.id),
            current: data
                .current_model
                .as_ref()
                .is_some_and(|c| c.provider == model.provider && c.id == model.id),
        })
        .collect()
}

fn thinking_choices(data: &CommandData) -> (Vec<Choice>, Option<String>) {
    if data.thinking_levels.is_empty() {
        return (Vec::new(), Some("No thinking levels are known yet.".to_owned()));
    }
    let items = data
        .thinking_levels
        .iter()
        .map(|level| Choice {
            label: level.as_str().to_owned(),
            detail: None,
            apply: format!("/thinking {}", level.as_str()),
            current: Some(level.as_str()) == data.thinking.as_deref(),
        })
        .collect();
    (items, None)
}

fn swarm_choices(data: &CommandData) -> Vec<Choice> {
    [SwarmMode::Simple, SwarmMode::Leads]
        .into_iter()
        .map(|mode| Choice {
            label: mode.name().to_owned(),
            detail: Some(mode.layers().to_owned()),
            apply: format!("/swarm {}", mode.name().to_ascii_lowercase()),
            current: match mode {
                SwarmMode::Simple => !data.leads_mode,
                SwarmMode::Leads => data.leads_mode,
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::ModelInfo;
    use spidair_types::ThinkingLevel;

    fn info(provider: &str, id: &str, label: &str) -> ModelInfo {
        ModelInfo {
            provider: provider.into(),
            id: id.into(),
            label: label.into(),
            ..ModelInfo::default()
        }
    }

    fn data() -> CommandData {
        CommandData {
            models: vec![
                info("anthropic", "claude-opus-5-5", "Claude Opus 5.5"),
                info("openai", "gpt-5", "GPT-5"),
            ],
            current_model: Some(info("openai", "gpt-5", "GPT-5")),
            thinking: Some("low".into()),
            thinking_levels: vec![ThinkingLevel::Off, ThinkingLevel::Low, ThinkingLevel::High],
            leads_mode: true,
            ..CommandData::default()
        }
    }

    #[test]
    fn the_model_choices_apply_by_provider_and_id_and_mark_the_current_one() {
        let model = choices("model", &data()).expect("a picker");
        assert_eq!(model.title, "Model");
        assert_eq!(model.reason, None);
        assert_eq!(model.items[0].label, "Claude Opus 5.5");
        assert_eq!(model.items[0].detail.as_deref(), Some("anthropic"));
        assert_eq!(model.items[0].apply, "/model anthropic/claude-opus-5-5");
        assert!(!model.items[0].current);
        assert_eq!(model.items[1].apply, "/model openai/gpt-5");
        assert!(model.items[1].current);
    }

    #[test]
    fn the_current_mark_is_on_one_model_not_on_its_provider_or_a_namesake() {
        let data = CommandData {
            models: vec![
                info("openai", "gpt-5", "GPT-5"),
                info("openai", "gpt-5-mini", "GPT-5 mini"),
                info("openrouter", "gpt-5", "GPT-5"),
            ],
            ..data()
        };
        let model = choices("model", &data).expect("a picker");
        let current: Vec<&str> = model
            .items
            .iter()
            .filter(|c| c.current)
            .map(|c| c.apply.as_str())
            .collect();
        assert_eq!(current, ["/model openai/gpt-5"]);
    }

    #[test]
    fn the_thinking_choices_are_the_levels_the_model_supports() {
        let thinking = choices("thinking", &data()).expect("a picker");
        let applies: Vec<&str> = thinking.items.iter().map(|c| c.apply.as_str()).collect();
        assert_eq!(applies, ["/thinking off", "/thinking low", "/thinking high"]);
        assert!(thinking.items[1].current, "low is the level in use");
        assert!(!thinking.items[0].current);
    }

    #[test]
    fn no_known_levels_is_an_empty_list_with_the_reason() {
        let none = CommandData {
            thinking_levels: Vec::new(),
            ..data()
        };
        let thinking = choices("thinking", &none).expect("a picker");
        assert_eq!(thinking.items, Vec::new());
        assert_eq!(thinking.reason.as_deref(), Some("No thinking levels are known yet."));
    }

    #[test]
    fn swarm_and_leads_list_both_modes_and_mark_the_session_mode() {
        for name in ["swarm", "leads"] {
            let swarm = choices(name, &data()).expect("a picker");
            assert_eq!(swarm.title, "Swarm mode");
            assert_eq!(swarm.items[0].label, "Simple");
            assert_eq!(swarm.items[0].apply, "/swarm simple");
            assert_eq!(swarm.items[0].detail.as_deref(), Some("3 layers: Me → Manager → Devs"));
            assert!(!swarm.items[0].current);
            assert_eq!(swarm.items[1].apply, "/swarm leads");
            assert!(swarm.items[1].current, "leads is the mode in use");
        }
    }

    #[test]
    fn each_apply_text_sends_what_its_choice_would_send_without_a_picker() {
        use crate::app::AppCommand;
        use crate::commands::{CommandOutcome, dispatch};
        let data = data();
        let thinking = choices("thinking", &data).expect("a picker");
        let levels = [ThinkingLevel::Off, ThinkingLevel::Low, ThinkingLevel::High];
        for (item, level) in thinking.items.iter().zip(levels) {
            assert_eq!(
                dispatch(&item.apply, &data),
                Some(CommandOutcome::Send(AppCommand::SetThinking(level)))
            );
        }
        let swarm = choices("swarm", &data).expect("a picker");
        assert_eq!(
            dispatch(&swarm.items[0].apply, &data),
            Some(CommandOutcome::Send(AppCommand::SetSwarm(SwarmMode::Simple)))
        );
        let model = choices("model", &data).expect("a picker");
        assert_eq!(
            dispatch(&model.items[0].apply, &data),
            Some(CommandOutcome::Send(AppCommand::SetModel {
                provider: "anthropic".into(),
                model_id: "claude-opus-5-5".into(),
            }))
        );
    }

    #[test]
    fn a_command_without_a_native_list_says_why() {
        let tree = choices("tree", &data()).expect("a picker");
        assert_eq!(tree.items, Vec::new());
        assert_eq!(tree.kind, "reason");
        assert!(tree.reason.is_some_and(|r| r.contains("desktop")));
    }

    #[test]
    fn a_hidden_command_is_its_kind_with_the_machine_page_note_and_no_items() {
        for name in ["resume", "import"] {
            let hidden = choices(name, &data()).expect("in the inventory");
            assert_eq!(hidden.kind, "hidden", "/{name}");
            assert_eq!(hidden.items, Vec::new(), "/{name}");
            assert_eq!(hidden.reason.as_deref(), Some(HIDDEN_NOTE), "/{name}");
        }
    }

    #[test]
    fn the_kinds_split_the_inventory_into_native_reason_and_hidden() {
        let kinds: Vec<&str> = PICKERS.iter().map(|p| p.access.kind()).collect();
        assert!(kinds.contains(&"native") && kinds.contains(&"reason") && kinds.contains(&"hidden"));
        let hidden: Vec<&str> = PICKERS
            .iter()
            .filter(|p| p.access == Access::Hidden)
            .map(|p| p.name)
            .collect();
        assert_eq!(hidden, ["resume", "import"]);
    }

    #[test]
    fn a_name_outside_the_inventory_has_no_choices() {
        assert_eq!(choices("quit", &data()), None);
        assert_eq!(choices("", &data()), None);
    }

    #[test]
    fn every_native_picker_has_items_for_the_default_data_it_needs() {
        for picker in PICKERS.iter().filter(|p| p.access == Access::Native) {
            let found = choices(picker.name, &data()).expect("in the inventory");
            assert!(!found.items.is_empty(), "/{} lists nothing", picker.name);
        }
    }
}
