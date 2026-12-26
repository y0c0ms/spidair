//! The tool hook that keeps a file's content before the session's first `edit` or `write` of it, for the Files tab
//! outside a git repository (see `spidair_tui::EditBaselines`).

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use serde_json::Value;
use spidair_agent::ToolHook;
use spidair_tui::EditBaselines;
use spidair_types::ToolOutput;

/// Records the target of `edit` and `write` calls before they run. It never blocks a call.
pub(crate) struct EditBaselineHook {
    store: EditBaselines,
    cwd: Mutex<PathBuf>,
}

impl EditBaselineHook {
    /// A hook recording into `store` the files of the workspace `cwd`.
    pub(crate) fn new(store: EditBaselines, cwd: PathBuf) -> Self {
        Self {
            store,
            cwd: Mutex::new(cwd),
        }
    }

    /// Moves the hook to the workspace `cwd`: the files recorded from the next edit on are its files, and the ones of the
    /// workspace before are forgotten, or the Files tab lists them as changes of this session.
    pub(crate) fn set_cwd(&self, cwd: PathBuf) {
        let mut own = self.cwd.lock().unwrap_or_else(PoisonError::into_inner);
        if *own != cwd {
            self.store.clear();
            *own = cwd;
        }
    }
}

impl ToolHook for EditBaselineHook {
    fn before(&self, tool: &str, args: &Value) -> Result<(), String> {
        if matches!(tool, "edit" | "write")
            && let Some(path) = args.get("path").and_then(Value::as_str)
        {
            let cwd = self.cwd.lock().unwrap_or_else(PoisonError::into_inner).clone();
            self.store.record(&cwd, path);
        }
        Ok(())
    }

    fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
        out
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_edit_call_records_the_old_content_before_the_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "old\n").unwrap();
        let store = EditBaselines::default();
        let hook = EditBaselineHook::new(store.clone(), dir.path().to_path_buf());
        hook.before("edit", &json!({"path": "a.txt"})).unwrap();
        std::fs::write(&file, "new\n").unwrap();
        hook.before("write", &json!({"path": "a.txt"})).unwrap();
        assert_eq!(store.scan(dir.path()).len(), 1);
    }

    #[test]
    fn moving_to_another_workspace_forgets_the_files_of_the_one_before() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let edited = |dir: &std::path::Path, hook: &EditBaselineHook| {
            hook.before("write", &json!({"path": "a.txt"})).unwrap();
            std::fs::write(dir.join("a.txt"), "new\n").unwrap();
        };
        let store = EditBaselines::default();
        let hook = EditBaselineHook::new(store.clone(), one.path().to_path_buf());
        edited(one.path(), &hook);
        hook.set_cwd(one.path().to_path_buf());
        assert_eq!(store.scan(one.path()).len(), 1, "the same workspace keeps its files");
        hook.set_cwd(two.path().to_path_buf());
        assert_eq!(store.scan(two.path()), [], "no file of the other workspace");
        edited(two.path(), &hook);
        let changes = store.scan(two.path());
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "a.txt");
    }

    #[test]
    fn other_tools_and_calls_without_a_path_record_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "old\n").unwrap();
        let store = EditBaselines::default();
        let hook = EditBaselineHook::new(store.clone(), dir.path().to_path_buf());
        hook.before("bash", &json!({"path": "a.txt"})).unwrap();
        hook.before("edit", &json!({})).unwrap();
        std::fs::write(dir.path().join("a.txt"), "new\n").unwrap();
        assert_eq!(store.scan(dir.path()).len(), 0);
    }
}
