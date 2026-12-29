//! The `todo` tool of the agent, offered in every mode. Its list is restored from the session: the `details` of the
//! `todo` tool results on the active path (Node keeps it the same way), so a resume, `/tree` or a fork shows the list
//! as it was at that point. A `/todo clear` entry on the path empties it, as Node's `stateFromBranch` does.

use std::sync::Arc;

use spidair_session::{Entry, Session};
use spidair_todo::{TOOL_NAME, TodoState, TodoStore, TodoTool};
use spidair_types::{Message, Result};

/// The custom entry `/todo clear` appends (Node's `CLEAR_ENTRY`).
pub const CLEAR_ENTRY: &str = "spidair-todo-clear";

/// The todo tool, holding the list the session had at its active path (empty for no session). Its [`TodoStore`] is the
/// one the host hands the extensions (`TodoTool::store`), so away decides about the same list the tool writes.
pub fn todo_tool(session: Option<&Session>) -> Result<Arc<TodoTool>> {
    let state = session.map_or_else(TodoState::default, session_state);
    Ok(Arc::new(TodoTool::new(TodoStore::new(state))))
}

/// The list at the end of the session's active path, read through the index: only the todo results and the clear
/// entries are parsed (a resumed 64 MB branch of tool output costs what its few todo lines cost). A failed read gives an
/// empty list.
pub fn session_state(session: &Session) -> TodoState {
    session_list(session).unwrap_or_default()
}

/// [`session_state`], `None` when the path holds no list of the engine's tool and no clear entry: nothing was ever written,
/// or by another tool.
pub fn session_list(session: &Session) -> Option<TodoState> {
    let entries = session.path_named(&[TOOL_NAME], &[CLEAR_ENTRY], false).ok()?;
    last_state(entries)
}

/// The list at the end of `entries` (a session's active path, in order): the `state` of the last `todo` tool result,
/// and a `/todo clear` entry empties it. Node's `stateFromBranch`.
pub fn branch_state(entries: impl IntoIterator<Item = Entry>) -> TodoState {
    last_state(entries).unwrap_or_default()
}

fn last_state(entries: impl IntoIterator<Item = Entry>) -> Option<TodoState> {
    let mut state = None;
    for entry in entries {
        match entry {
            Entry::Custom(c) if c.custom_type == CLEAR_ENTRY => state = Some(TodoState::default()),
            Entry::Message(m) => match m.message {
                Message::ToolResult(r) if r.tool_name == TOOL_NAME => {
                    if let Some(s) = r.details.as_ref().and_then(TodoState::from_details) {
                        state = Some(s);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    state
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use spidair_todo::{Action, NewItem, TodoParams, TodoStatus};
    use spidair_types::{Tool, ToolContext, ToolOutcome, ToolResultMessage};

    use super::*;

    fn one(text: &str) -> TodoState {
        let p = TodoParams {
            action: Action::Set,
            items: Some(vec![NewItem {
                text: text.into(),
                status: Some(TodoStatus::Pending),
            }]),
            id: None,
            text: None,
            status: None,
        };
        TodoStore::default().apply(&p).state
    }

    fn result(state: &TodoState) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: "c".into(),
            tool_name: TOOL_NAME.into(),
            content: Vec::new(),
            details: Some(json!({"state": state, "action": "set"})),
            is_error: false,
            timestamp: 0,
            ..ToolResultMessage::default()
        })
    }

    #[test]
    fn the_last_todo_result_wins_and_a_clear_entry_empties_the_list() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let mut s = Session::create(dir.path(), dir.path()).unwrap_or_else(|e| panic!("{e}"));
        let (a, b) = (one("a"), one("b"));
        s.append_message(result(&a)).unwrap_or_else(|e| panic!("{e}"));
        s.append_message(result(&b)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(branch_state(s.path_reader()), b);
        s.append_custom(CLEAR_ENTRY, Some(json!({})))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(branch_state(s.path_reader()), TodoState::default());
        s.append_message(result(&a)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(branch_state(s.path_reader()), a);
        assert_eq!(branch_state([]), TodoState::default());
    }

    #[tokio::test]
    async fn the_list_comes_back_from_the_session_results() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let cwd = dir.path();
        let mut session = Session::create(dir.path(), cwd).unwrap_or_else(|e| panic!("{e}"));
        let tool: Arc<dyn Tool> = todo_tool(Some(&session)).unwrap_or_else(|e| panic!("{e}"));
        let out = tool
            .execute(
                "c1".into(),
                json!({"action": "set", "items": [{"text": "a"}]}),
                ToolContext::default(),
            )
            .await;
        let Ok(ToolOutcome::Done(out)) = out else {
            panic!("the todo tool did not finish");
        };
        session
            .append_message(Message::ToolResult(out.into_message("c1", TOOL_NAME)))
            .unwrap_or_else(|e| panic!("{e}"));
        let restored: Arc<dyn Tool> = todo_tool(Some(&session)).unwrap_or_else(|e| panic!("{e}"));
        let again = restored
            .execute("c2".into(), json!({"action": "list"}), ToolContext::default())
            .await;
        let Ok(ToolOutcome::Done(out)) = again else {
            panic!("the todo tool did not finish");
        };
        assert_eq!(
            out.details
                .and_then(|d| d["state"]["items"][0]["text"].as_str().map(str::to_owned)),
            Some("a".into())
        );
        assert!(todo_tool(None).is_ok());
    }
}
