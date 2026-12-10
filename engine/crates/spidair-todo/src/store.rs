//! The shared list and its restore from the session. The tool and the widget hold clones of one [`TodoStore`].

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Deserialize;
use serde_json::Value;

use crate::list::{Applied, TodoParams, TodoState, apply};

/// The list shared between the tool, the widget and the session. Cloning shares the same list.
#[derive(Debug, Clone, Default)]
pub struct TodoStore {
    inner: Arc<Mutex<TodoState>>,
}

impl TodoStore {
    /// A store holding `state` (for example one [`rebuild`]t from the session).
    pub fn new(state: TodoState) -> Self {
        Self {
            inner: Arc::new(Mutex::new(state)),
        }
    }

    /// A copy of the list as it is now.
    pub fn snapshot(&self) -> TodoState {
        self.lock().clone()
    }

    /// Runs one call under the lock and keeps the resulting state (unchanged on error).
    pub fn apply(&self, p: &TodoParams) -> Applied {
        let mut guard = self.lock();
        let applied = apply(&guard, p);
        *guard = applied.state.clone();
        applied
    }

    /// Replaces the list (a session rebuild or a restore).
    pub fn replace(&self, state: TodoState) {
        *self.lock() = state;
    }

    // A poisoned lock still holds a whole list (every write replaces it in one step), so read through it.
    fn lock(&self) -> MutexGuard<'_, TodoState> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl TodoState {
    /// The `state` of a tool result's `details` (the list after that call); `None` when there is none.
    pub fn from_details(details: &Value) -> Option<TodoState> {
        details.get("state").and_then(|s| TodoState::deserialize(s).ok())
    }
}

/// The list at the end of `details` (session order, the `details` of the `todo` tool results on the active path):
/// the last readable one wins, an empty list when there is none. Node keeps the list the same way, so it follows
/// the session branch on restart, `/tree` and fork.
pub fn rebuild<'a>(details: impl IntoIterator<Item = &'a Value>) -> TodoState {
    details
        .into_iter()
        .filter_map(TodoState::from_details)
        .last()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::list::{Action, NewItem, TodoStatus};

    fn add(text: &str) -> TodoParams {
        TodoParams {
            action: Action::Add,
            items: None,
            id: None,
            text: Some(text.into()),
            status: None,
        }
    }

    fn one(text: &str) -> TodoState {
        let items = vec![NewItem {
            text: text.into(),
            status: Some(TodoStatus::InProgress),
        }];
        let p = TodoParams {
            action: Action::Set,
            items: Some(items),
            id: None,
            text: None,
            status: None,
        };
        TodoStore::default().apply(&p).state
    }

    #[test]
    fn clones_share_the_list() {
        let store = TodoStore::new(TodoState::default());
        let other = store.clone();
        let r = other.apply(&add("ship"));
        assert_eq!(r.message, "Added #1.");
        assert_eq!(store.snapshot().items[0].text, "ship");
        store.replace(one("again"));
        assert_eq!(other.snapshot().items[0].text, "again");
    }

    #[test]
    fn failed_call_leaves_the_stored_list_alone() {
        let store = TodoStore::new(one("keep"));
        let bad = TodoParams {
            action: Action::Remove,
            items: None,
            id: Some(7),
            text: None,
            status: None,
        };
        assert!(store.apply(&bad).error.is_some());
        assert_eq!(store.snapshot(), one("keep"));
    }

    fn details_of(s: &TodoState) -> Value {
        json!({"state": s, "action": "set"})
    }

    #[test]
    fn details_round_trip_and_last_readable_wins() {
        let s = one("a");
        let data = details_of(&s);
        assert_eq!(TodoState::from_details(&data), Some(s.clone()));
        assert_eq!(TodoState::from_details(&json!({"other": 1})), None);
        let later = details_of(&one("b"));
        let junk = json!({"state": "not a list"});
        assert_eq!(rebuild([&data, &later, &junk]), one("b"));
        assert_eq!(rebuild([&data, &json!(null)]), s);
        assert_eq!(rebuild(std::iter::empty()), TodoState::default());
    }

    #[test]
    fn store_from_rebuild_restores_the_list_after_restart() {
        let saved = details_of(&one("resume me"));
        let store = TodoStore::new(rebuild([&saved]));
        assert_eq!(store.snapshot().items[0].text, "resume me");
        assert_eq!(store.snapshot().items[0].status, TodoStatus::InProgress);
    }
}
