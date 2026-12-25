//! The diagrams the panel can show, with a current index. Pure state: no key handling here.

use super::Diagram;

/// Diagrams in the order they were opened, and the one shown. Cycling wraps at both ends.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DiagramStore {
    diagrams: Vec<Diagram>,
    current: usize,
}

impl DiagramStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a diagram after the others and make it the current one.
    pub fn push(&mut self, d: Diagram) {
        self.diagrams.push(d);
        self.current = self.diagrams.len() - 1;
    }

    /// The diagram shown, if any.
    #[must_use]
    pub fn current(&self) -> Option<&Diagram> {
        self.diagrams.get(self.current)
    }

    /// Show the next diagram; after the last one, the first.
    pub fn next(&mut self) {
        if !self.diagrams.is_empty() {
            self.current = (self.current + 1) % self.diagrams.len();
        }
    }

    /// Show the previous diagram; before the first one, the last.
    pub fn prev(&mut self) {
        if !self.diagrams.is_empty() {
            self.current = (self.current + self.diagrams.len() - 1) % self.diagrams.len();
        }
    }

    /// Replaces the current diagram with `d` (the same diagram at another zoom level).
    pub fn replace_current(&mut self, d: Diagram) {
        if let Some(slot) = self.diagrams.get_mut(self.current) {
            *slot = d;
        }
    }

    /// Remove the current diagram; the one before it becomes current (the first one when it was first).
    pub fn close(&mut self) {
        if self.current < self.diagrams.len() {
            self.diagrams.remove(self.current);
            self.current = self.current.saturating_sub(1);
        }
    }
}
