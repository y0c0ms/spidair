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

/// The commitments of one process, read at each budget check. The subagent runner sets the reader once; until then
/// nothing is committed.
#[derive(Clone, Default)]
pub struct Commitments(Arc<OnceLock<Arc<dyn Fn() -> Commitment + Send + Sync>>>);

impl Commitments {
    /// Sets the reader. A second call keeps the first reader.
    pub fn set(&self, read: impl Fn() -> Commitment + Send + Sync + 'static) {
        let _ = self.0.set(Arc::new(read));
    }

    /// The commitments now.
    pub fn get(&self) -> Commitment {
        self.0.get().map_or(Commitment::default(), |read| read())
    }
}
