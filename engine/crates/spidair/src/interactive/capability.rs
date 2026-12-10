//! The host side of the `/model` panel's Ctrl+D (and Alt+D): the highlighted model becomes, or stops being, a model a
//! subagent may run on. The flag is saved in `models.json` — `providers.<provider>.modelOverrides.<id>.subagent`, the
//! per-model user state the registry already reads — so it survives the session, and the operator is told once.
//! The panel has already flipped the mark and the dimming it shows; this is the write behind it, and then the rebuild:
//! the model list the host serves was built when the session started, before this write, so it is re-read from the
//! files and pushed — otherwise reopening `/model` would show the old value.

use spidair_tui::widgets::Level;

use super::Controls;

/// Saves `subagent` for `provider/model_id`, re-reads the models from the files, and notices: what the model is now,
/// and that it is stored. Reopening `/model` shows the saved state, not the list the session was loaded with.
pub(super) fn set(controls: &Controls, provider: &str, model_id: &str, subagent: bool) {
    let id = format!("{provider}/{model_id}");
    let file = controls.agent_dir.join(spidair_config::MODELS_JSON);
    // The mark is the whole rule: `[sub]` is `subagent: true`, and taking it off removes the override (no `false` is
    // written, so the panel never shows a second state for "not marked").
    let flag = subagent.then_some(true);
    match spidair_config::models_json::set_subagent(&file, provider, model_id, flag) {
        Ok(()) => {
            controls.notify(
                if subagent {
                    format!("{id}: [sub], subagents may run on it (saved in models.json)")
                } else {
                    format!("{id}: no longer [sub], subagents will not run on it (saved in models.json)")
                },
                Level::Info,
            );
            // The list the host serves is the one it built at startup, before this write: rebuild it from the file
            // (no network, no refresh) and push it, so the next `/model` shows what was just saved.
            match controls.host.reread_models() {
                Ok(_) => controls.refresh_commands(),
                Err(e) => controls.notify(format!("{id}: the model list was not re-read: {e}"), Level::Warning),
            }
        }
        Err(e) => controls.notify(
            format!("{id}: the subagent capability was not saved: {e}"),
            Level::Error,
        ),
    }
}
