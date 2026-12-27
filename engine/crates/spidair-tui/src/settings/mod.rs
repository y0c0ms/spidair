//! The settings page model: the rows every extension contributes, the page that navigates and edits them, and the
//! render of its lines. Port of `_shared/settings-page.ts` and `_shared/settings-render.ts` (the Pi settings action is
//! left out: the Rust app has no Pi selector).
//!
//! Pure: no globals and no file access. The host builds a [`Registry`], registers one source per owner, collects the
//! rows with the settings value it read, and opens a [`SettingsPage`] on them. The page returns a [`PageAction`] for
//! each key; the host applies the change or writes the save.

mod page;
pub mod pins;
mod render;
mod row;

use std::collections::HashSet;

use serde_json::Value;

pub use page::{PageAction, SettingsPage};
pub use render::MAX_ROWS;
pub use row::{
    Button, Dir, RowKind, SaveKey, Section, SessionKey, SettingRow, Tone, clamp, next_value, number_value,
    parse_number, value_text,
};

/// A function that returns the rows of one owner, given the settings value.
pub type RowSource = fn(&Value) -> Vec<SettingRow>;

/// The row sources of the owners, in registration order.
#[derive(Debug, Default)]
pub struct Registry {
    sources: Vec<(String, RowSource)>,
}

impl Registry {
    /// Registers the rows of `owner`. Registering the same owner again replaces its source and keeps its place.
    pub fn register(&mut self, owner: impl Into<String>, source: RowSource) {
        let owner = owner.into();
        match self.sources.iter_mut().find(|(name, _)| *name == owner) {
            Some(entry) => entry.1 = source,
            None => self.sources.push((owner, source)),
        }
    }

    /// The rows of every owner, in registration order. When two rows share an id the first one wins.
    pub fn rows(&self, settings: &Value) -> Vec<SettingRow> {
        let mut seen = HashSet::new();
        self.sources
            .iter()
            .flat_map(|(_, source)| source(settings))
            .filter(|row| seen.insert(row.id.clone()))
            .collect()
    }

    /// The registered owners, in registration order.
    pub fn owners(&self) -> Vec<String> {
        self.sources.iter().map(|(name, _)| name.clone()).collect()
    }
}
