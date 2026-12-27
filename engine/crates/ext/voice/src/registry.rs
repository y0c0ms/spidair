//! The registry of extension phrases (design 9.4, VM-68, F21). The check and the insert happen under one lock, so two
//! extensions racing for a phrase cannot both win it (loom: `tests/loom.rs`).

#[cfg(feature = "loom")]
use loom::sync::Mutex;
#[cfg(not(feature = "loom"))]
use std::sync::Mutex;

use crate::phrases::{builtins, normalise};

/// A phrase an extension registered: what it stores (VM-68) and where it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The extension that registered it.
    pub owner: String,
    /// The normalised phrase.
    pub phrase: String,
    /// One line for the help.
    pub description: String,
    /// The command the extension runs (`Extension::command`).
    pub command: String,
    /// The arguments the command gets with the phrase.
    pub args: String,
}

/// Why a phrase was not registered (F21). Each message names the phrase and everything it collides with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The phrase has no word in it.
    Empty,
    /// The phrase is a built-in one.
    Builtin {
        /// The normalised phrase.
        phrase: String,
        /// The built-in's description.
        builtin: String,
        /// The extension that tried to register it.
        extension: String,
    },
    /// Another extension has the phrase already.
    Registered {
        /// The normalised phrase.
        phrase: String,
        /// The extension that has it.
        owner: String,
        /// The extension that tried to register it.
        extension: String,
    },
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "a voice phrase needs at least one word"),
            Self::Builtin {
                phrase,
                builtin,
                extension,
            } => write!(
                f,
                "\"{phrase}\" is the built-in phrase ({builtin}); extension {extension} cannot register it"
            ),
            Self::Registered {
                phrase,
                owner,
                extension,
            } => write!(
                f,
                "\"{phrase}\" is already registered by extension {owner}; extension {extension} cannot register it"
            ),
        }
    }
}

impl std::error::Error for Refusal {}

/// The extension phrases, in registration order.
pub struct PhraseRegistry {
    entries: Mutex<Vec<Entry>>,
}

fn lock<T>(mutex: &Mutex<T>) -> impl std::ops::DerefMut<Target = T> + '_ {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

impl Default for PhraseRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl PhraseRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
        }
    }

    /// Registers `phrase` (normalised first) for `command` of extension `owner`, with `description` and the arguments
    /// `args`. Refused when the phrase is a built-in one or another extension has it (F21).
    ///
    /// # Errors
    ///
    /// The [`Refusal`] that says why.
    pub fn register(
        &self,
        owner: &str,
        phrase: &str,
        description: &str,
        command: &str,
        args: &str,
    ) -> Result<(), Refusal> {
        let phrase = normalise(phrase);
        if phrase.is_empty() {
            return Err(Refusal::Empty);
        }
        if let Some(builtin) = builtins().into_iter().find(|b| b.phrase == phrase) {
            return Err(Refusal::Builtin {
                phrase,
                builtin: builtin.description,
                extension: owner.to_owned(),
            });
        }
        let mut entries = lock(&self.entries);
        if let Some(existing) = entries.iter().find(|entry| entry.phrase == phrase) {
            return Err(Refusal::Registered {
                phrase,
                owner: existing.owner.clone(),
                extension: owner.to_owned(),
            });
        }
        entries.push(Entry {
            owner: owner.to_owned(),
            phrase,
            description: description.to_owned(),
            command: command.to_owned(),
            args: args.to_owned(),
        });
        Ok(())
    }

    /// The entry of the phrase `text` (normalised first), if an extension registered it.
    #[must_use]
    pub fn lookup(&self, text: &str) -> Option<Entry> {
        let normal = normalise(text);
        lock(&self.entries).iter().find(|entry| entry.phrase == normal).cloned()
    }

    /// Every registered entry, in registration order.
    #[must_use]
    pub fn entries(&self) -> Vec<Entry> {
        lock(&self.entries).clone()
    }
}
