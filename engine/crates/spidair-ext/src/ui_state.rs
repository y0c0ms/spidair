//! Host UI state visible to extensions.
//!
//! Holds the working-row visibility, the hidden-thinking label, the tools-expanded flag, and the per-extension
//! depth of open blocking prompts. Each setter reports whether the host must push a change, so a change is
//! pushed once and no-op writes stay silent.

use std::collections::HashMap;

/// What the thinking row shows while the model reasons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HiddenThinking {
    /// The built-in collapsed row (`thinking · N lines (ctrl+t to show)`).
    Builtin,
    /// No thinking row at all. Set by an empty label.
    Hidden,
    /// An extension-provided label that replaces the built-in row.
    Custom(String),
}

/// Host UI state visible to extensions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiState {
    working_visible: bool,
    hidden_thinking: HiddenThinking,
    tools_expanded: bool,
    /// Open blocking prompts per extension id. An entry exists only while its depth is above zero.
    prompt_depth: HashMap<String, usize>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            working_visible: true,
            hidden_thinking: HiddenThinking::Builtin,
            tools_expanded: false,
            prompt_depth: HashMap::new(),
        }
    }
}

impl UiState {
    /// Whether the working row is shown.
    #[must_use]
    pub fn working_visible(&self) -> bool {
        self.working_visible
    }

    /// Show or hide the working row. The value sticks: nothing else resets it.
    pub fn set_working_visible(&mut self, visible: bool) {
        self.working_visible = visible;
    }

    /// The current hidden-thinking label setting.
    #[must_use]
    pub fn hidden_thinking_label(&self) -> &HiddenThinking {
        &self.hidden_thinking
    }

    /// Set the hidden-thinking label. `Some("")` hides the row, `None` restores the built-in row, and
    /// `Some(text)` shows `text` in its place.
    pub fn set_hidden_thinking_label(&mut self, label: Option<&str>) {
        self.hidden_thinking = match label {
            Some("") => HiddenThinking::Hidden,
            None => HiddenThinking::Builtin,
            Some(text) => HiddenThinking::Custom(text.to_string()),
        };
    }

    /// Whether tool output is expanded (shared with ctrl+o).
    #[must_use]
    pub fn tools_expanded(&self) -> bool {
        self.tools_expanded
    }

    /// Flip the tools-expanded flag and return the new value.
    pub fn toggle_tools_expanded(&mut self) -> bool {
        self.tools_expanded = !self.tools_expanded;
        self.tools_expanded
    }

    /// Set the tools-expanded flag. Returns `true` only if the value changed, so the host pushes once per change.
    pub fn set_tools_expanded(&mut self, expanded: bool) -> bool {
        let changed = self.tools_expanded != expanded;
        self.tools_expanded = expanded;
        changed
    }

    /// Record one more open blocking prompt for `ext`. Returns `true` only on the outermost open (depth 0 to 1),
    /// which is when the host emits `ui_prompt_start`.
    pub fn ui_prompt_open(&mut self, ext: &str) -> bool {
        let depth = self.prompt_depth.entry(ext.to_string()).or_insert(0);
        *depth += 1;
        *depth == 1
    }

    /// Record one closed blocking prompt for `ext`. Returns `true` only on the outermost close (depth 1 to 0),
    /// which is when the host emits `ui_prompt_end`. Closing at depth 0 is a no-op that returns `false`.
    pub fn ui_prompt_close(&mut self, ext: &str) -> bool {
        match self.prompt_depth.get_mut(ext) {
            Some(depth) if *depth > 1 => {
                *depth -= 1;
                false
            }
            Some(_) => {
                self.prompt_depth.remove(ext);
                true
            }
            None => false,
        }
    }
}
