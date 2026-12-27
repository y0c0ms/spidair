// Adapted from oh-my-pi (MIT, Copyright (c) 2025 Mario Zechner), packages/coding-agent/src/plan-mode/state.ts @ v18.20.0.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether plan mode is on. Clones share the flag, so the gate, the propose tool and the UI see one state.
#[derive(Debug, Clone, Default)]
pub struct PlanMode {
    on: Arc<AtomicBool>,
}

impl PlanMode {
    /// True while planning (read-only).
    pub fn enabled(&self) -> bool {
        self.on.load(Ordering::Acquire)
    }

    /// Turns plan mode on or off.
    pub fn set(&self, on: bool) {
        self.on.store(on, Ordering::Release);
    }

    /// Flips plan mode and returns the new state.
    pub fn toggle(&self) -> bool {
        let was = self.on.fetch_xor(true, Ordering::AcqRel);
        !was
    }
}
