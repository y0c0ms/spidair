//! Effects an extension asks the host to perform after an event.
//!
//! An extension pushes effects through [`crate::registry::Cx`] while it handles an event. The host takes them
//! with `Registry::take_effects` and applies them in the order they were pushed. The JSON form uses a `kind`
//! tag in `snake_case`. The Node replay side uses the same names and fields.
//!
//! This is the phase-1 contract. Phase 2 (WASM plugins, wasmtime + WIT) mirrors it: variants, fields and JSON names
//! must stay in step with the WIT interface. No WASM code exists yet.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The custom type of a [`Effect::SystemNotice`] message: what the host gives the agent and what the extension that sent it
/// recognises when it is in the conversation.
pub const SYSTEM_NOTICE_TYPE: &str = "system_notice";

/// One host action requested by an extension.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Effect {
    /// Show a notice to the user at `level` (for example `info`, `warning`, or `error`).
    /// The host shows `message` in the UI at that severity.
    Notify {
        /// Severity of the notice.
        level: String,
        /// Text shown to the user.
        message: String,
    },
    /// Write `message` to the `spidair.log` file only. Nothing is shown: an optional integration's notice that the
    /// operator reads in the log, not on the screen.
    Log {
        /// Text of the log line.
        message: String,
    },
    /// Send `text` to the agent as a user message. `trigger_turn` starts a turn right away.
    /// The host queues the message in the session; with `trigger_turn` it also starts a turn.
    SendMessage {
        /// The message text.
        text: String,
        /// Whether sending the message starts an agent turn.
        trigger_turn: bool,
    },
    /// Tell the agent `text` as a hidden notice (a custom message the screen does not show). It never starts a turn and
    /// it is not a queued message: while a run is active it joins the run's next request, and when the agent is idle it
    /// joins the conversation at once. Alt+Up (`dequeue`) cannot take it back, and it is saved with the session.
    SystemNotice {
        /// The notice text the agent reads.
        text: String,
    },
    /// Take back the queued messages (steering, follow-ups, a run's riders) whose text is one of `texts`, so the agent
    /// never reads them. For a message an extension sent for a state that has ended (away's prompts, once the operator is
    /// back). A message already delivered is not affected.
    WithdrawQueued {
        /// The texts of the user messages to take back.
        texts: Vec<String>,
    },
    /// Block the action that is being decided, with a human-readable `reason`.
    /// The host refuses the action and shows `reason` to the user.
    Block {
        /// Why the action was blocked.
        reason: String,
    },
    /// Append an entry of `entry_type` with `data` to the session log.
    /// The host writes the entry to the session log as is; it does not interpret `data`.
    AppendEntry {
        /// The entry type name.
        entry_type: String,
        /// The entry payload as JSON.
        data: serde_json::Value,
    },
    /// Send `text` to the agent as a user message, with an optional delivery mode `deliver_as`
    /// (the Pi `pi.sendUserMessage` call). `None` means the host picks the default delivery.
    SendUserMessage {
        /// The message text.
        text: String,
        /// Delivery mode name, or `None` for the default.
        deliver_as: Option<String>,
    },
    /// Set the status line entry `key` (the Pi `ctx.ui.setStatus` call).
    /// The host shows `text` under `key`; `None` clears that entry.
    SetStatus {
        /// Name of the status entry.
        key: String,
        /// Text to show, or `None` to clear the entry.
        text: Option<String>,
    },
    /// Set the widget `key` to `lines` (the Pi `ctx.ui.setWidget` call).
    /// The host renders `lines` as the widget body; `null` removes the widget.
    SetWidget {
        /// Name of the widget.
        key: String,
        /// Widget content as JSON, or `null` when the widget is absent.
        lines: serde_json::Value,
    },
    /// Abort the current agent turn (the Pi `ctx.abort()` call).
    /// The host cancels the running turn.
    Abort {},
    /// Emit `data` on the event bus `channel` (the Pi `pi.events.emit` call).
    /// The host delivers `data` to the subscribers of `channel`.
    EventsEmit {
        /// Name of the event channel.
        channel: String,
        /// Event payload as JSON.
        data: serde_json::Value,
    },
    /// Register a tool called `name` (the Pi `pi.registerTool` call). Only the name is recorded here.
    /// The host makes the tool known under `name`.
    RegisterTool {
        /// Name of the tool.
        name: String,
    },
    /// Register a slash command called `name` (the Pi `pi.registerCommand` call). Only the name is recorded here.
    /// The host makes the command known under `name`.
    RegisterCommand {
        /// Name of the command.
        name: String,
    },
    /// Run `program` with `args` as a detached process (the host's process runner, not the extension's). The host
    /// discards its output, kills it after `timeout_ms`, and does not show a failure: it logs the command, its exit
    /// status and its stderr instead. The extension does not wait for it. The host runs the requests in push order.
    /// Used by the herdr integration (`herdr pane report-agent ...`).
    RunProcess {
        /// Program to run (a path or a name on the host's `PATH`).
        program: String,
        /// Arguments, one per element; no shell is involved.
        args: Vec<String>,
        /// Environment variables set for this process, on top of the inherited ones (herdr: the pane's socket).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
        /// Kill the process after this many milliseconds.
        timeout_ms: u64,
    },
    /// File a harness report as a Forgejo issue on `repo` at `base_url` (the feedback extension's filing).
    /// The host reads the API token from the file `token_file` (a leading `~/` is the home directory); the token is
    /// never part of this effect. The host lists the open issues with `label` in `repo`: when one has `title` it
    /// posts `comment` on it, otherwise it creates the label (colour `label_color`) if missing and files an issue
    /// with `title` and `body`. The host applies its own timeout; a failure is not reported back to the agent.
    FileIssue {
        /// Forgejo base URL, without the `/api/v1` part.
        base_url: String,
        /// Repository as `owner/name`.
        repo: String,
        /// Path of the file that holds the API token.
        token_file: String,
        /// Label that marks the issues this extension files.
        label: String,
        /// Label colour as `#rrggbb`, used when the label is created.
        label_color: String,
        /// Title of a new issue.
        title: String,
        /// Body of a new issue.
        body: String,
        /// Comment posted when an open issue with `title` exists.
        comment: String,
    },
    /// A call with no spidair counterpart, recorded as is so it is never silently dropped.
    /// The host does nothing with it except report `detail` in its log.
    Unsupported {
        /// What the extension asked for, as text.
        detail: String,
    },
}

#[cfg(test)]
mod tests {
    use super::{BTreeMap, Effect};
    use serde_json::json;

    #[test]
    fn run_process_has_its_exact_shape_and_reads_back() {
        // spec: EXT.md section 8.3 (the host runs a process on the extension's behalf; no shell, output discarded)
        let effect = Effect::RunProcess {
            program: "herdr".to_string(),
            args: vec!["pane".to_string(), "release-agent".to_string()],
            env: BTreeMap::new(),
            timeout_ms: 2000,
        };
        let value = serde_json::to_value(&effect).expect("serialize");
        assert_eq!(
            value,
            json!({ "kind": "run_process", "program": "herdr", "args": ["pane", "release-agent"], "timeout_ms": 2000 })
        );
        let back: Effect = serde_json::from_value(value).expect("deserialize");
        assert_eq!(back, effect);
    }
}
