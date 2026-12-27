//! `/todo` (Node `extensions/todo/index.ts`, the command): `/todo` shows the list, `/todo clear` empties it, and
//! `/todo collapse|expand` sets the widget size. The list is the session's active path (Node's `stateFromBranch`), which
//! is the list the todo tool keeps: every call is a `todo` result there.

use serde_json::json;
use spidair_todo::{TodoState, TodoStore, list_text};
use spidair_tui::app::UiRequest;
use spidair_tui::todo_widget::WIDGET_KEY;
use spidair_tui::widgets::{Level, Placement};
use tokio::sync::mpsc::UnboundedSender;

use crate::compact_host::{SharedSession, lock};
use crate::todo::CLEAR_ENTRY;

fn notify(ui: &UnboundedSender<UiRequest>, text: impl Into<String>, level: Level) {
    ui.send(UiRequest::Notify {
        text: text.into(),
        level,
    })
    .ok();
}

/// Runs `/todo <arg>` (the trimmed argument, as Node's `args.trim().toLowerCase()`).
pub(crate) fn run(ui: &UnboundedSender<UiRequest>, session: Option<&SharedSession>, store: &TodoStore, args: &str) {
    match args.trim().to_lowercase().as_str() {
        // The widget size is not ported (Node's `collapsed` flag is in the widget): Node shows nothing for these either.
        "collapse" | "expand" => {}
        "clear" => clear(ui, session, store),
        _ => notify(ui, list_text(&current(session)), Level::Info),
    }
}

/// The list at the end of the session's active path; an empty list with no session file.
fn current(session: Option<&SharedSession>) -> TodoState {
    match session {
        Some(shared) => crate::todo::session_state(&lock(shared)),
        None => TodoState::default(),
    }
}

/// `/todo clear`: records the clear in the session (so a restart keeps it), empties the list the tool and away mode have and the
/// Todo tab, removes the widget, and says so.
fn clear(ui: &UnboundedSender<UiRequest>, session: Option<&SharedSession>, store: &TodoStore) {
    if let Some(shared) = session
        && let Err(e) = lock(shared).append_custom(CLEAR_ENTRY, Some(json!({})))
    {
        return notify(ui, format!("Todo list not cleared: {e}"), Level::Error);
    }
    store.replace(TodoState::default());
    ui.send(UiRequest::SetTodo(Box::default())).ok();
    ui.send(UiRequest::SetWidget {
        key: WIDGET_KEY.into(),
        lines: None,
        placement: Placement::AboveEditor,
    })
    .ok();
    notify(ui, "Todo list cleared.", Level::Info);
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};
    use spidair_session::Session;
    use spidair_todo::{TOOL_NAME, TodoState};
    use spidair_types::{Message, ToolResultMessage};
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;
    use crate::todo::branch_state;

    fn session_with_list(dir: &std::path::Path, state: &TodoState) -> SharedSession {
        let mut s = Session::create(dir, dir).unwrap_or_else(|e| panic!("{e}"));
        s.append_message(Message::ToolResult(ToolResultMessage {
            tool_call_id: "c".into(),
            tool_name: TOOL_NAME.into(),
            content: Vec::new(),
            details: Some(json!({"state": state, "action": "set"})),
            is_error: false,
            timestamp: 0,
            ..ToolResultMessage::default()
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        Arc::new(Mutex::new(s))
    }

    fn state(items: &[(&str, &str)]) -> TodoState {
        let items: Vec<Value> = items
            .iter()
            .enumerate()
            .map(|(i, (t, s))| json!({"id": i + 1, "text": t, "status": s}))
            .collect();
        serde_json::from_value(json!({"items": items, "nextId": items.len() + 1})).unwrap_or_else(|e| panic!("{e}"))
    }

    fn drain(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> Vec<UiRequest> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    fn notice(req: &UiRequest) -> (&str, Level) {
        match req {
            UiRequest::Notify { text, level } => (text.as_str(), *level),
            other => panic!("not a notice: {other:?}"),
        }
    }

    #[test]
    fn show_lists_the_session_list_in_nodes_words() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let list = state(&[
            ("write tests", "done"),
            ("ship it", "in_progress"),
            ("ask", "blocked"),
            ("docs", "pending"),
        ]);
        let shared = session_with_list(dir.path(), &list);
        let (ui, mut rx) = unbounded_channel();
        run(&ui, Some(&shared), &TodoStore::default(), "");
        let out = drain(&mut rx);
        assert_eq!(out.len(), 1);
        assert_eq!(
            notice(&out[0]),
            (
                "[x] #1 write tests\n[~] #2 ship it\n[!] #3 ask\n[ ] #4 docs",
                Level::Info
            )
        );
        run(&ui, Some(&shared), &TodoStore::default(), "  NOPE  ");
        assert_eq!(
            notice(&drain(&mut rx)[0]).0,
            "[x] #1 write tests\n[~] #2 ship it\n[!] #3 ask\n[ ] #4 docs"
        );
    }

    #[test]
    fn show_with_no_list_and_with_no_session_says_no_todos() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let shared: SharedSession = Arc::new(Mutex::new(
            Session::create(dir.path(), dir.path()).unwrap_or_else(|e| panic!("{e}")),
        ));
        let (ui, mut rx) = unbounded_channel();
        run(&ui, Some(&shared), &TodoStore::default(), "");
        assert_eq!(notice(&drain(&mut rx)[0]), ("No todos.", Level::Info));
        run(&ui, None, &TodoStore::default(), "");
        assert_eq!(notice(&drain(&mut rx)[0]), ("No todos.", Level::Info));
    }

    #[test]
    fn collapse_and_expand_show_nothing() {
        let (ui, mut rx) = unbounded_channel();
        run(&ui, None, &TodoStore::default(), "collapse");
        run(&ui, None, &TodoStore::default(), "Expand");
        assert!(drain(&mut rx).is_empty());
    }

    #[test]
    fn clear_records_the_clear_removes_the_widget_and_says_so() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let list = state(&[("a", "pending")]);
        let shared = session_with_list(dir.path(), &list);
        let (ui, mut rx) = unbounded_channel();
        let store = TodoStore::new(list);
        run(&ui, Some(&shared), &store, "clear");
        assert_eq!(
            store.snapshot(),
            TodoState::default(),
            "the tool and away mode have no list either"
        );
        let out = drain(&mut rx);
        assert!(matches!(&out[0], UiRequest::SetTodo(state) if **state == TodoState::default()));
        assert!(matches!(
            &out[1],
            UiRequest::SetWidget { key, lines: None, placement: Placement::AboveEditor } if key == WIDGET_KEY
        ));
        assert_eq!(notice(&out[2]), ("Todo list cleared.", Level::Info));
        assert_eq!(branch_state(lock(&shared).path_reader()), TodoState::default());
    }
}
