//! What a process has promised to its children: their allocations while they are live, their spend once they ended.

use std::sync::{Arc, OnceLock};

/// Tokens and dollars promised away to children. Counted as spent by the process's own budget checks.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Commitment {
    /// Tokens committed.
    pub tokens: u64,
    /// Dollars committed.
    pub cost_usd: f64,
}

type Reader = OnceLock<Arc<dyn Fn() -> Commitment + Send + Sync>>;

/// The commitments of one process, read at each budget check. The subagent runner sets the readers once; until then
/// nothing is committed.
#[derive(Clone, Default)]
pub struct Commitments {
    all: Arc<Reader>,
    spent: Arc<Reader>,
}

impl Commitments {
    /// Sets the reader. A second call keeps the first reader.
    pub fn set(&self, read: impl Fn() -> Commitment + Send + Sync + 'static) {
        let _ = self.all.set(Arc::new(read));
    }

    /// Sets the reader of what the children have spent so far, the part of [`Commitments::get`] that no longer waits
    /// to be spent. A second call keeps the first reader.
    pub fn set_spent(&self, read: impl Fn() -> Commitment + Send + Sync + 'static) {
        let _ = self.spent.set(Arc::new(read));
    }

    /// The commitments now.
    pub fn get(&self) -> Commitment {
        self.all.get().map_or(Commitment::default(), |read| read())
    }

    /// What the children have spent now.
    pub fn spent(&self) -> Commitment {
        self.spent.get().map_or(Commitment::default(), |read| read())
    }
}
