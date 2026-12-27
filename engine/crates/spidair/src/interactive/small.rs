//! The host arms of the small ports' commands: /trust, /changelog, /bug, /todo, /auto-compact, the
//! `/model` favourites (Alt+S) and the `/model` subagent capability (Ctrl+D, Alt+D).
//! Kept out of `apply` in interactive.rs, which is at its file size budget.

use ext_builtin::AFK_INLINE_COMMAND;
use spidair::config::Env;
use spidair_tui::app::AppCommand;

use super::{Controls, capability, favorites, trust};

pub(super) fn apply(controls: &Controls, command: AppCommand) {
    match command {
        AppCommand::Trust => trust::show(&controls.ui, &controls.agent_dir, &controls.cwd()),
        AppCommand::SetFavorite {
            provider,
            model_id,
            favorite,
        } => {
            favorites::set(controls, &format!("{provider}/{model_id}"), favorite);
        }
        AppCommand::SetSubagentCapability {
            provider,
            model_id,
            subagent,
        } => capability::set(controls, &provider, &model_id, subagent),
        AppCommand::Changelog => crate::changelog::show(&controls.ui),
        AppCommand::Bug(hint) => crate::bug_report::spawn(
            controls.ui.clone(),
            controls.session.as_ref(),
            &controls.cwd(),
            controls.agent.config().model,
            &hint,
        ),
        AppCommand::Todo(args) => crate::cmd_todo::run(&controls.ui, controls.session.as_ref(), &controls.todo, &args),
        // The away extension owns away mode: `/afk` is its own command (`pi.registerCommand("afk")` in Node).
        AppCommand::Afk(args) => controls.ext.command(&controls.agent, "afk", &args),
        AppCommand::AfkInline(args) => controls.ext.command(&controls.agent, AFK_INLINE_COMMAND, &args),
        AppCommand::AutoCompact(args) => crate::cmd_auto_compact::run(
            &controls.ui,
            &Env::process(),
            &controls.agent_dir,
            &controls.host.available_models(),
            &args,
        ),
        _ => {}
    }
}
