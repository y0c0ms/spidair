//! The footer's host values, fed by the relay: the context and usage text at each run's end, the usage wait note and
//! the swarm count on the relay's 1 s tick. The footer is shown only when one of them changed.

use std::sync::Arc;

use spidair_tui::app::UiRequest;
use spidair_tui::footer::FooterData;
use spidair_usage::footer_text;

use super::lock_state;
use super::relay::Relay;
use crate::compact_host::lock;

/// What the Todo tab shows of the agent's newest `todo` tool result: `None` when nothing has to be sent (no result of
/// that tool yet, or the newest one is the one already shown), `Some(state)` when the tab must change. `shown` is the
/// result the tab holds, by the id of the call that produced it.
///
/// A newest result that carries no list sends the empty list: the operator sees that the list is gone, not an older
/// list that no longer holds. A newer result always replaces an older one.
fn todo_to_show(
    newest: Option<(String, Option<serde_json::Value>)>,
    shown: &mut Option<(String, spidair_todo::TodoState)>,
) -> Option<spidair_todo::TodoState> {
    let (call, details) = newest?;
    if shown.as_ref().is_some_and(|(shown_call, _)| *shown_call == call) {
        return None;
    }
    let state = details
        .as_ref()
        .and_then(spidair_todo::TodoState::from_details)
        .unwrap_or_default();
    *shown = Some((call, state.clone()));
    Some(state)
}

/// How many providers the footer names: the current model's first, then those of the live subagent runs (the cap the
/// footer text keeps too).
const MAX_FOOTER_PROVIDERS: usize = 3;

impl Relay {
    /// The run ended: the footer's context is the agent's messages now (a compaction during the run replaced them),
    /// and the usage text is fetched again and the host values fed.
    pub(super) fn run_ended(&mut self) {
        let controls = &self.controls;
        let messages = controls.agent.messages();
        let edited = controls
            .session
            .as_ref()
            .is_some_and(|s| lock(s).context_edit_follows_usage());
        controls.footer(|f| {
            f.set_context(&messages);
            f.set_context_edited(edited);
        });
        self.fetch_usage();
        self.feed();
    }

    /// Changes the footer under the state lock; `change` says whether it changed what is shown, and only then is the
    /// footer sent to the UI.
    pub(super) fn update_footer(&self, change: impl FnOnce(&mut FooterData) -> bool) {
        let mut state = lock_state(&self.controls.state);
        if change(&mut state.footer) {
            self.controls
                .ui
                .send(UiRequest::SetFooterData(Box::new(state.footer.clone())))
                .ok();
        }
    }

    /// Pushes the todo list the agent's newest `todo` tool result carries into the Todo tab. The tab used to stay on
    /// "no items" while the agent maintained a real list: nothing on this side ever called the view. One source of
    /// truth (the tool result), not a second copy of the state, and only that result is read: `messages()` cloned the
    /// whole conversation under the agent's lock once a second, forever.
    ///
    /// The newest result decides. An older list never stands in for one that carries none (the tool failed, or sent
    /// nothing): the tab goes to the empty list then, unless the newest result is the one already shown.
    pub(super) fn push_todo(&mut self) {
        let newest = self.controls.agent.last_tool_details(spidair_todo::TOOL_NAME);
        let first = self.last_todo.is_none();
        let Some(mut state) = todo_to_show(newest, &mut self.last_todo) else {
            return;
        };
        if first {
            // The first look is at a conversation that may be a resumed one, whose list was emptied with `/todo clear` after its
            // last result: the store was read from the session and knows.
            state = self.controls.todo.snapshot();
        }
        self.controls.ui.send(UiRequest::SetTodo(Box::new(state))).ok();
    }

    /// Sets the footer's wait note, its swarm count and whether the session is saved, and shows the footer when one of them
    /// changed.
    pub(super) fn feed(&mut self) {
        let resume = self.controls.agent.usage_wait_status();
        let resume_pending = resume.is_some();
        let wait_note = resume
            .map(|status| format!("{status} · esc cancels"))
            .or_else(|| self.controls.agent.usage_wait_note());
        let swarm = self.runs.active().len();
        let not_saved = self
            .controls
            .session
            .as_ref()
            .is_some_and(|s| !lock(s).takes_messages());
        self.update_footer(|f| {
            let changed = wait_note != f.wait_note
                || swarm != f.swarm
                || resume_pending != f.resume_pending
                || not_saved != f.not_saved;
            f.resume_pending = resume_pending;
            f.wait_note = wait_note;
            f.swarm = swarm;
            f.not_saved = not_saved;
            changed
        });
    }

    /// Starts a usage fetch unless one is running; its text comes back through [`Relay::set_usage`]. The fetch reads
    /// the usage service (live, with the cache as fallback), so it never runs on the relay loop. Only the providers in
    /// use are asked for in the footer (see [`Relay::usage_providers`]).
    pub(super) fn fetch_usage(&mut self) {
        if std::mem::replace(&mut self.usage_fetching, true) {
            return;
        }
        let providers = self.usage_providers();
        let service = Arc::clone(&self.usage);
        let done = self.usage_tx.clone();
        tokio::spawn(async move {
            done.send(footer_text(&service.report().await, &providers)).ok();
        });
    }

    /// The providers the footer may name, in order: the current model's provider first, then those of the live
    /// subagent runs, oldest first. Deduplicated, at most [`MAX_FOOTER_PROVIDERS`]: a run that inherits this process's
    /// model has no model of its own, so it adds nothing (its provider is the current one, already first).
    pub(super) fn usage_providers(&self) -> Vec<String> {
        let current = self.controls.agent.config().model.provider;
        // The snapshot keeps the runs in start order, so which provider survives the cap is stable (`active` does not).
        let live = self.runs.snapshot().into_iter().filter(|n| !n.status.is_final());
        let mut providers: Vec<String> = Vec::new();
        for provider in std::iter::once(current).chain(
            live.filter_map(|node| node.model)
                .filter_map(|model| model.split('/').next().map(str::to_owned)),
        ) {
            if !providers.contains(&provider) {
                providers.push(provider);
            }
            if providers.len() == MAX_FOOTER_PROVIDERS {
                break;
            }
        }
        providers
    }

    /// The usage text of a finished fetch; shown when it changed.
    pub(super) fn set_usage(&mut self, text: Option<String>) {
        self.usage_fetching = false;
        self.update_footer(|f| {
            let changed = text != f.usage;
            f.usage = text;
            changed
        });
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use spidair_todo::{TodoItem, TodoState, TodoStatus};

    use super::*;

    fn list(item: &str) -> TodoState {
        TodoState {
            items: vec![TodoItem {
                id: 1,
                text: item.to_owned(),
                status: TodoStatus::Pending,
            }],
            next_id: 2,
        }
    }

    /// The `details` a todo tool result carries for `state`.
    fn details(state: &TodoState) -> serde_json::Value {
        json!({"state": state, "action": "set"})
    }

    #[test]
    fn the_newest_result_is_shown_once_and_a_newer_one_replaces_it() {
        let mut shown = None;
        let a = list("a");
        assert_eq!(
            todo_to_show(None, &mut shown),
            None,
            "no todo result yet: nothing to send"
        );
        assert_eq!(
            todo_to_show(Some(("c1".to_owned(), Some(details(&a)))), &mut shown),
            Some(a.clone()),
            "the list the result carries"
        );
        assert_eq!(shown, Some(("c1".to_owned(), a)));
        assert_eq!(
            todo_to_show(Some(("c1".to_owned(), Some(details(&list("a"))))), &mut shown),
            None,
            "the same result on the next tick needs no second message"
        );
        let b = list("b");
        assert_eq!(
            todo_to_show(Some(("c2".to_owned(), Some(details(&b)))), &mut shown),
            Some(b.clone()),
            "a newer result replaces the list"
        );
        assert_eq!(shown, Some(("c2".to_owned(), b)));
    }

    #[test]
    fn a_newest_result_that_carries_no_list_clears_a_stale_one() {
        let mut shown = None;
        let a = list("a");
        assert_eq!(
            todo_to_show(Some(("c1".to_owned(), Some(details(&a)))), &mut shown),
            Some(a)
        );
        // The newest call is an error, so it carries no list: the older list must not stay on the tab.
        assert_eq!(
            todo_to_show(Some(("c2".to_owned(), None)), &mut shown),
            Some(TodoState::default()),
            "the empty list, not the older one"
        );
        assert_eq!(
            todo_to_show(Some(("c2".to_owned(), None)), &mut shown),
            None,
            "that result is shown already"
        );
        let junk = json!({"state": "not a list"});
        assert_eq!(
            todo_to_show(Some(("c3".to_owned(), Some(junk))), &mut shown),
            Some(TodoState::default()),
            "a list that does not parse counts as none"
        );
    }
}
