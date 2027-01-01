//! One utterance, routed and handled (design 9.1). A control phrase is decided from the run state, an extension phrase
//! runs its command, and a navigation phrase names a view. Only a prompt reaches the agent.

use serde_json::Value;
use spidair_ext::registry::Registry as ExtRegistry;

use crate::phrases::{Route, route};
use crate::registry::PhraseRegistry;
use crate::state::{Act, RunState, decide};

/// What became of an utterance.
#[derive(Debug, Clone, PartialEq)]
pub enum Handled {
    /// Local actions for the voice session (no model call).
    Acts(Vec<Act>),
    /// The extension answer of a matched extension phrase (no model call).
    Extension(Option<Value>),
    /// The view name of a navigation phrase (no model call); the caller resolves it.
    Navigate(String),
    /// A prompt for the agent, as spoken; it steers the run when one is active.
    Prompt(String),
}

/// Routes and handles `text` against the registered phrases, the extensions and the run state.
pub fn handle_utterance(
    text: &str,
    phrases: &PhraseRegistry,
    extensions: &mut ExtRegistry,
    state: &RunState,
) -> Handled {
    match route(text, phrases) {
        Route::Control(control) => Handled::Acts(decide(control, state)),
        Route::Extension { owner, command, args } => Handled::Extension(extensions.command_of(&owner, &command, &args)),
        Route::Navigate(name) => Handled::Navigate(name),
        Route::Prompt(prompt) => Handled::Prompt(prompt),
    }
}
