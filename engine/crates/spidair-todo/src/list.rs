//! The list model and its update rules (Node `list.ts`: `applyTodo`, `listText`, `counts`).

use serde::{Deserialize, Serialize};

/// Where an item stands. `Blocked`: cannot go on without something outside the agent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    /// Not started (the default).
    #[default]
    Pending,
    /// Being worked on; at most one item at a time.
    InProgress,
    /// Finished.
    Done,
    /// Waiting for a decision, access or a broken dependency.
    Blocked,
}

impl TodoStatus {
    /// The marker `list_text` prints.
    fn mark(self) -> &'static str {
        match self {
            Self::Pending => "[ ]",
            Self::InProgress => "[~]",
            Self::Done => "[x]",
            Self::Blocked => "[!]",
        }
    }

    /// The status in words, as the result text names it ("in progress").
    pub fn words(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in progress",
            Self::Done => "done",
            Self::Blocked => "blocked",
        }
    }
}

/// One item of the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    /// Stable id, `#1`, `#2`, ... (a removed id is not reused).
    pub id: u64,
    /// What the step is.
    pub text: String,
    /// Where it stands.
    pub status: TodoStatus,
}

impl TodoItem {
    /// The item as the model reads it: `[x] #3 write tests`.
    pub fn line(&self) -> String {
        format!("{} #{} {}", self.status.mark(), self.id, self.text)
    }
}

/// The whole list. Serialized as Node writes it (`{"items": [...], "nextId": n}`), so session entries read both ways.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoState {
    /// The items in order.
    pub items: Vec<TodoItem>,
    /// The id the next added item gets.
    pub next_id: u64,
}

impl Default for TodoState {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            next_id: 1,
        }
    }
}

impl TodoState {
    /// Items that are not done, in order (what the widget draws).
    pub fn open_items(&self) -> impl Iterator<Item = &TodoItem> {
        self.items.iter().filter(|t| t.status != TodoStatus::Done)
    }

    /// `(done, total)` item counts.
    pub fn counts(&self) -> (usize, usize) {
        let done = self.items.iter().filter(|t| t.status == TodoStatus::Done).count();
        (done, self.items.len())
    }

    /// The one-line progress a call reports, `3/7 done`; `None` for an empty list.
    pub fn progress(&self) -> Option<String> {
        let (done, total) = self.counts();
        (total > 0).then(|| format!("{done}/{total} done"))
    }
}

/// What the tool was asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Replace the whole list.
    Set,
    /// Append one item.
    Add,
    /// Change one item by id.
    Update,
    /// Remove one item by id.
    Remove,
    /// Empty the list.
    Clear,
    /// Show the list.
    List,
}

/// One entry of a `set` call.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NewItem {
    /// The step text.
    pub text: String,
    /// Its status; pending when absent.
    #[serde(default)]
    pub status: Option<TodoStatus>,
}

/// The arguments of a `todo` call.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TodoParams {
    /// The action.
    pub action: Action,
    /// For `set`: the full ordered list.
    #[serde(default)]
    pub items: Option<Vec<NewItem>>,
    /// For `update` and `remove`: the item id.
    #[serde(default)]
    pub id: Option<u64>,
    /// For `add`: the text; for `update`: the new text.
    #[serde(default)]
    pub text: Option<String>,
    /// For `add` and `update`: the new status.
    #[serde(default)]
    pub status: Option<TodoStatus>,
}

/// The outcome of [`apply`]: the state after it, the result text, and the error when the call failed (the state
/// is then unchanged).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// The list after the call.
    pub state: TodoState,
    /// The result text (`Error: ...` on failure).
    pub message: String,
    /// The failure reason, `None` on success.
    pub error: Option<String>,
}

fn fail(state: &TodoState, error: impl Into<String>) -> Applied {
    let error = error.into();
    Applied {
        state: state.clone(),
        message: format!("Error: {error}"),
        error: Some(error),
    }
}

fn ok(state: TodoState, message: impl Into<String>) -> Applied {
    Applied {
        state,
        message: message.into(),
        error: None,
    }
}

/// Only one item is in progress at a time: starting `active` moves every other in-progress item back to pending.
fn single(items: &mut [TodoItem], active: u64) {
    for t in items.iter_mut() {
        if t.id != active && t.status == TodoStatus::InProgress {
            t.status = TodoStatus::Pending;
        }
    }
}

/// Runs one call on `state`.
pub fn apply(state: &TodoState, p: &TodoParams) -> Applied {
    match p.action {
        Action::Set => set(state, p),
        Action::Add => add(state, p),
        Action::Update => update(state, p),
        Action::Remove => remove(state, p),
        Action::Clear => ok(TodoState::default(), "Cleared the list."),
        Action::List => ok(state.clone(), list_text(state)),
    }
}

fn set(state: &TodoState, p: &TodoParams) -> Applied {
    let Some(news) = p.items.as_ref().filter(|i| !i.is_empty()) else {
        return fail(state, "items required for set");
    };
    let mut items: Vec<TodoItem> = news
        .iter()
        .zip(1_u64..)
        .map(|(n, id)| TodoItem {
            id,
            text: n.text.trim().to_owned(),
            status: n.status.unwrap_or_default(),
        })
        .collect();
    // Node keeps the first in-progress item when several are sent.
    if let Some(first) = items.iter().find(|t| t.status == TodoStatus::InProgress).map(|t| t.id) {
        single(&mut items, first);
    }
    let count = items.len();
    let next_id = items.last().map_or(1, |t| t.id + 1);
    ok(TodoState { items, next_id }, format!("Set {count} todos."))
}

fn add(state: &TodoState, p: &TodoParams) -> Applied {
    let Some(text) = p.text.as_deref().map(str::trim).filter(|t| !t.is_empty()) else {
        return fail(state, "text required for add");
    };
    let id = state.next_id;
    let status = p.status.unwrap_or_default();
    let mut items = state.items.clone();
    items.push(TodoItem {
        id,
        text: text.to_owned(),
        status,
    });
    if status == TodoStatus::InProgress {
        single(&mut items, id);
    }
    ok(TodoState { items, next_id: id + 1 }, format!("Added #{id}."))
}

fn update(state: &TodoState, p: &TodoParams) -> Applied {
    let Some(id) = p.id else {
        return fail(state, "id required for update");
    };
    let Some(found) = state.items.iter().find(|t| t.id == id) else {
        return fail(state, format!("#{id} not found"));
    };
    let next = TodoItem {
        id,
        text: p
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map_or_else(|| found.text.clone(), str::to_owned),
        status: p.status.unwrap_or(found.status),
    };
    let mut items: Vec<TodoItem> = state
        .items
        .iter()
        .map(|t| if t.id == id { next.clone() } else { t.clone() })
        .collect();
    if next.status == TodoStatus::InProgress {
        single(&mut items, id);
    }
    let words = next.status.words();
    ok(
        TodoState {
            items,
            next_id: state.next_id,
        },
        format!("#{id} {words}."),
    )
}

fn remove(state: &TodoState, p: &TodoParams) -> Applied {
    let Some(id) = p.id else {
        return fail(state, "id required for remove");
    };
    if !state.items.iter().any(|t| t.id == id) {
        return fail(state, format!("#{id} not found"));
    }
    let items = state.items.iter().filter(|t| t.id != id).cloned().collect();
    ok(
        TodoState {
            items,
            next_id: state.next_id,
        },
        format!("Removed #{id}."),
    )
}

/// The list as the model reads it: one line per item, `[ ] #1 text`; `No todos.` when empty.
pub fn list_text(state: &TodoState) -> String {
    if state.items.is_empty() {
        return "No todos.".to_owned();
    }
    state.items.iter().map(TodoItem::line).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(text: &str, status: Option<TodoStatus>) -> NewItem {
        NewItem {
            text: text.into(),
            status,
        }
    }

    fn params(action: Action) -> TodoParams {
        TodoParams {
            action,
            items: None,
            id: None,
            text: None,
            status: None,
        }
    }

    fn set_of(items: Vec<NewItem>) -> TodoState {
        let p = TodoParams {
            items: Some(items),
            ..params(Action::Set)
        };
        apply(&TodoState::default(), &p).state
    }

    fn statuses(s: &TodoState) -> Vec<TodoStatus> {
        s.items.iter().map(|t| t.status).collect()
    }

    #[test]
    fn set_numbers_items_and_keeps_only_the_first_in_progress() {
        let s = set_of(vec![
            item(" a ", None),
            item("b", Some(TodoStatus::InProgress)),
            item("c", Some(TodoStatus::InProgress)),
        ]);
        assert_eq!(s.items[0].text, "a");
        assert_eq!(
            statuses(&s),
            [TodoStatus::Pending, TodoStatus::InProgress, TodoStatus::Pending]
        );
        assert_eq!((s.next_id, s.items.len()), (4, 3));
    }

    #[test]
    fn set_needs_items() {
        let before = set_of(vec![item("kept", None)]);
        let a = apply(&before, &params(Action::Set));
        assert_eq!(a.error.as_deref(), Some("items required for set"));
        assert_eq!(a.message, "Error: items required for set");
        assert_eq!(a.state, before);
        let empty = TodoParams {
            items: Some(vec![]),
            ..params(Action::Set)
        };
        assert!(apply(&before, &empty).error.is_some());
    }

    #[test]
    fn add_starts_pending_or_in_progress_and_ids_are_never_reused() {
        let s = set_of(vec![item("a", None)]);
        let add = |text: &str, status| TodoParams {
            text: Some(text.into()),
            status,
            ..params(Action::Add)
        };
        let r = apply(&s, &add("  b ", Some(TodoStatus::InProgress)));
        assert_eq!(r.message, "Added #2.");
        assert_eq!(r.state.items[1].text, "b");
        let r2 = apply(&r.state, &add("c", None));
        assert_eq!(r2.state.items[2].id, 3);
        assert_eq!(
            apply(&s, &add("   ", None)).error.as_deref(),
            Some("text required for add")
        );
        assert!(apply(&s, &params(Action::Add)).error.is_some());
    }

    #[test]
    fn add_in_progress_moves_the_other_one_back() {
        let s = set_of(vec![item("a", Some(TodoStatus::InProgress))]);
        let p = TodoParams {
            text: Some("b".into()),
            status: Some(TodoStatus::InProgress),
            ..params(Action::Add)
        };
        assert_eq!(
            statuses(&apply(&s, &p).state),
            [TodoStatus::Pending, TodoStatus::InProgress]
        );
    }

    #[test]
    fn update_changes_status_and_text_and_keeps_the_rest() {
        let s = set_of(vec![item("a", Some(TodoStatus::InProgress)), item("b", None)]);
        let r = apply(
            &s,
            &TodoParams {
                id: Some(2),
                status: Some(TodoStatus::InProgress),
                ..params(Action::Update)
            },
        );
        assert_eq!(r.message, "#2 in progress.");
        assert_eq!(statuses(&r.state), [TodoStatus::Pending, TodoStatus::InProgress]);
        let renamed = apply(
            &r.state,
            &TodoParams {
                id: Some(1),
                text: Some("  new  ".into()),
                ..params(Action::Update)
            },
        );
        assert_eq!(renamed.state.items[0].text, "new");
        assert_eq!(renamed.state.items[0].status, TodoStatus::Pending);
        let blank = apply(
            &r.state,
            &TodoParams {
                id: Some(2),
                text: Some("  ".into()),
                status: Some(TodoStatus::Blocked),
                ..params(Action::Update)
            },
        );
        assert_eq!(blank.state.items[1].text, "b");
        assert_eq!(blank.message, "#2 blocked.");
    }

    #[test]
    fn update_and_remove_report_unknown_ids() {
        let s = set_of(vec![item("a", None)]);
        let up = TodoParams {
            id: Some(99),
            status: Some(TodoStatus::Done),
            ..params(Action::Update)
        };
        let r = apply(&s, &up);
        assert_eq!(r.error.as_deref(), Some("#99 not found"));
        assert_eq!(r.state, s);
        let rm = TodoParams {
            id: Some(99),
            ..params(Action::Remove)
        };
        assert_eq!(apply(&s, &rm).error.as_deref(), Some("#99 not found"));
        assert_eq!(
            apply(&s, &params(Action::Update)).error.as_deref(),
            Some("id required for update")
        );
        assert_eq!(
            apply(&s, &params(Action::Remove)).error.as_deref(),
            Some("id required for remove")
        );
    }

    #[test]
    fn remove_keeps_next_id_and_clear_resets_it() {
        let s = set_of(vec![item("a", None), item("b", None)]);
        let r = apply(
            &s,
            &TodoParams {
                id: Some(2),
                ..params(Action::Remove)
            },
        );
        assert_eq!(r.message, "Removed #2.");
        assert_eq!((r.state.items.len(), r.state.next_id), (1, 3));
        let c = apply(&r.state, &params(Action::Clear));
        assert_eq!(c.state, TodoState::default());
        assert_eq!(c.message, "Cleared the list.");
    }

    #[test]
    fn list_shows_markers_and_empty_text() {
        let s = set_of(vec![
            item("p", None),
            item("i", Some(TodoStatus::InProgress)),
            item("d", Some(TodoStatus::Done)),
            item("b", Some(TodoStatus::Blocked)),
        ]);
        assert_eq!(list_text(&s), "[ ] #1 p\n[~] #2 i\n[x] #3 d\n[!] #4 b");
        assert_eq!(list_text(&TodoState::default()), "No todos.");
        let r = apply(&s, &params(Action::List));
        assert_eq!((r.state == s, r.message == list_text(&s), r.error), (true, true, None));
    }

    #[test]
    fn open_items_skip_done_and_counts() {
        let s = set_of(vec![
            item("a", Some(TodoStatus::Done)),
            item("b", None),
            item("c", Some(TodoStatus::Blocked)),
        ]);
        let open: Vec<&str> = s.open_items().map(|t| t.text.as_str()).collect();
        assert_eq!(open, ["b", "c"]);
        assert_eq!(s.counts(), (1, 3));
    }

    #[test]
    fn progress_is_done_over_total_and_none_when_empty() {
        let s = set_of(vec![
            item("a", Some(TodoStatus::Done)),
            item("b", None),
            item("c", Some(TodoStatus::Done)),
            item("d", Some(TodoStatus::InProgress)),
        ]);
        assert_eq!(s.progress().as_deref(), Some("2/4 done"));
        assert_eq!(TodoState::default().progress(), None);
    }

    #[test]
    fn state_serializes_like_node() {
        let s = set_of(vec![item("a", Some(TodoStatus::InProgress))]);
        let v = serde_json::to_value(&s).unwrap_or_default();
        assert_eq!(
            v,
            serde_json::json!({"items": [{"id": 1, "text": "a", "status": "in_progress"}], "nextId": 2})
        );
        assert_eq!(serde_json::from_value::<TodoState>(v).ok(), Some(s));
    }
}
