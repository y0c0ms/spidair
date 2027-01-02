//! The tool hook: snapshots the file an `edit` or `write` call is about to change.

use serde_json::Value;
use spidair_agent::ToolHook;
use spidair_types::ToolOutput;

use crate::SharedCheckpoints;

/// Snapshots the target of `edit` and `write` calls in the open turn. Other tools (`bash` included) are not tracked.
/// Fails closed: when the snapshot cannot be taken the call is blocked, so the edit it would make cannot be rewound.
pub struct CheckpointHook {
    shared: SharedCheckpoints,
}

impl CheckpointHook {
    /// A hook over the store `shared`.
    pub fn new(shared: SharedCheckpoints) -> Self {
        Self { shared }
    }
}

impl ToolHook for CheckpointHook {
    fn before(&self, tool: &str, args: &Value) -> Result<(), String> {
        if !matches!(tool, "edit" | "write") {
            return Ok(());
        }
        let Some(path) = args.get("path").and_then(Value::as_str) else {
            return Ok(());
        };
        let mut store = self
            .shared
            .lock()
            .map_err(|_| "Blocked: the checkpoint store is unavailable.".to_owned())?;
        // The file the tool will write: `@src/x` and `~/x` are not files of the folder.
        let file = spidair_types::path::expand(path, &std::env::home_dir().unwrap_or_default());
        store
            .snapshot(&file)
            .map_err(|e| format!("Blocked: could not checkpoint {path} before the edit ({e}). Nothing was changed."))
    }

    fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
        out
    }
}
