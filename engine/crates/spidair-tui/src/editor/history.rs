//! Prompt history: the submitted prompts, newest last, stored as one JSON string per line.

use std::path::Path;

use spidair_types::Result;

/// Most prompts kept; older ones drop off.
const MAX: usize = 500;

/// Submitted prompts for Up/Down browsing in the [`Editor`](super::Editor).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct History {
    /// Oldest first.
    entries: Vec<String>,
}

impl History {
    /// Appends a prompt, skipping blank text and a repeat of the newest entry; keeps the newest 500.
    pub fn add(&mut self, text: &str) {
        if text.trim().is_empty() || self.entries.last().is_some_and(|last| last == text) {
            return;
        }
        self.entries.push(text.to_owned());
        if self.entries.len() > MAX {
            self.entries.remove(0);
        }
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when there are no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The entry `back` steps from the newest (`0` is the newest).
    pub fn get(&self, back: usize) -> Option<&str> {
        let i = self.entries.len().checked_sub(back + 1)?;
        self.entries.get(i).map(String::as_str)
    }

    /// Reads a history file; a missing file is an empty history, lines that are not JSON strings are skipped.
    pub fn load(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let mut history = Self::default();
        for entry in text.lines().filter_map(|l| serde_json::from_str::<String>(l).ok()) {
            history.add(&entry);
        }
        Ok(history)
    }

    /// Writes the history to `path`, one JSON string per line, creating the parent directory.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut out = String::new();
        for entry in &self.entries {
            out.push_str(&serde_json::to_string(entry)?);
            out.push('\n');
        }
        Ok(std::fs::write(path, out)?)
    }
}
